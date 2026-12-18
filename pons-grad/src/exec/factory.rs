//! Factory cache-miss reads. Exec RPC only — never ALCHEMY_RPC / cheap.

use crate::config::Config;
use crate::detect::poolkey::LaunchSnapshot;
use crate::wallet::fire_exec_rpc_url;
use alloy::primitives::{Address, B256};
use alloy::providers::{Provider, ProviderBuilder};
use alloy::rpc::types::TransactionReceipt;
use alloy::sol;
use anyhow::{Context, Result};

pub const TOKEN_LAUNCHED_TOPIC0: B256 =
    alloy::primitives::b256!("8d4aad4953d0ca700d468f3753aa14432d1b35b43ec6409f051fb6aa43a89607");

sol! {
    #[sol(rpc)]
    contract PonsV2Factory {
        struct LaunchedToken {
            address token;
            address curve;
            address deployer;
            address creatorFeeRecipient;
            address pairToken;
            uint256 graduationThreshold;
            uint24 poolFee;
            int24 tickSpacing;
            uint16 creatorTaxBps;
            bool buybackEnabled;
            uint8 phase;
            uint256 sweptQuote;
            uint256 sweptTokens;
            uint256 sweptAt;
            bool exists;
        }

        function getLaunchedToken(address token) external view returns (LaunchedToken memory);
    }
}

pub async fn get_launched_token(cfg: &Config, token: Address) -> Result<Option<LaunchSnapshot>> {
    let exec = fire_exec_rpc_url(cfg)?;
    tracing::debug!(role = "exec", method = "getLaunchedToken", "rpc");
    let provider = ProviderBuilder::new().on_http(exec.parse().context("parse exec rpc")?);
    let factory = PonsV2Factory::new(cfg.pons_v2_factory, &provider);
    let launched = factory.getLaunchedToken(token).call().await?._0;
    if !launched.exists {
        return Ok(None);
    }
    Ok(Some(LaunchSnapshot {
        token: launched.token,
        curve: launched.curve,
        pair_token: launched.pairToken,
        pool_fee: u32::try_from(launched.poolFee).unwrap_or(0),
        tick_spacing: launched.tickSpacing.as_i32(),
    }))
}

pub async fn launch_snapshot_from_receipt(
    cfg: &Config,
    tx_hash: B256,
) -> Result<Option<LaunchSnapshot>> {
    let exec = fire_exec_rpc_url(cfg)?;
    tracing::debug!(role = "exec", method = "eth_getTransactionReceipt", "rpc");
    let provider = ProviderBuilder::new().on_http(exec.parse().context("parse exec rpc")?);
    let Some(receipt) = provider
        .get_transaction_receipt(tx_hash)
        .await
        .context("launch receipt")?
    else {
        return Ok(None);
    };
    let Some(partial) = snapshot_from_token_launched(&receipt, cfg.pons_v2_factory) else {
        return Ok(None);
    };
    match get_launched_token(cfg, partial.token).await {
        Ok(full) => Ok(full_snapshot_from_followup(full)),
        Err(_) => Ok(None),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenLaunchedIdentity {
    pub token: Address,
    pub curve: Address,
    pub pair_token: Address,
}

pub fn full_snapshot_from_followup(get_launched: Option<LaunchSnapshot>) -> Option<LaunchSnapshot> {
    get_launched
}

pub fn snapshot_from_token_launched(
    receipt: &TransactionReceipt,
    factory: Address,
) -> Option<TokenLaunchedIdentity> {
    for log in receipt.inner.logs() {
        let id = decode_token_launched_identity(
            log.inner.address,
            factory,
            log.topics(),
            log.data().data.as_ref(),
        );
        if id.is_some() {
            return id;
        }
    }
    None
}

/// TokenLaunched topics do not include fee/tick. Never invent config id=0.
pub fn decode_token_launched(
    log_address: Address,
    factory: Address,
    topics: &[B256],
    data: &[u8],
) -> Option<LaunchSnapshot> {
    let _ = decode_token_launched_identity(log_address, factory, topics, data)?;
    None
}

pub fn decode_token_launched_identity(
    log_address: Address,
    factory: Address,
    topics: &[B256],
    data: &[u8],
) -> Option<TokenLaunchedIdentity> {
    if log_address != factory || topics.len() < 4 || topics[0] != TOKEN_LAUNCHED_TOPIC0 {
        return None;
    }
    let token = Address::from_word(topics[1]);
    let curve = Address::from_word(topics[2]);
    if data.len() < 32 {
        return None;
    }
    let pair_token = Address::try_from(&data[12..32]).ok()?;
    Some(TokenLaunchedIdentity {
        token,
        curve,
        pair_token,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn factory() -> Address {
        "0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e"
            .parse()
            .unwrap()
    }

    fn token() -> Address {
        "0x1234567890123456789012345678901234567890"
            .parse()
            .unwrap()
    }

    fn curve() -> Address {
        "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap()
    }

    fn token_launched_topics() -> (Address, Vec<B256>, Vec<u8>) {
        let mut data = vec![0u8; 96];
        data[12..32].copy_from_slice(Address::ZERO.as_slice());
        (
            factory(),
            vec![
                TOKEN_LAUNCHED_TOPIC0,
                token().into_word(),
                curve().into_word(),
                Address::from([9u8; 20]).into_word(),
            ],
            data,
        )
    }

    #[test]
    fn receipt_only_partial_is_not_a_fire_snapshot() {
        let (factory, topics, data) = token_launched_topics();
        assert!(
            decode_token_launched(factory, factory, &topics, &data).is_none(),
            "TokenLaunched topics must not become a fire snapshot (no hardcoded tick 200)"
        );
    }

    #[test]
    fn token_launched_topics_decode_identity_only() {
        let (factory, topics, data) = token_launched_topics();
        let id = decode_token_launched_identity(factory, factory, &topics, &data).unwrap();
        assert_eq!(id.token, token());
        assert_eq!(id.curve, curve());
        assert_eq!(id.pair_token, Address::ZERO);
    }

    #[test]
    fn launch_snapshot_from_receipt_does_not_fallback_to_partial() {
        let prod = include_str!("factory.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("factory production");
        assert!(
            !prod.contains("Ok(Some(partial))"),
            "must not persist/fire a receipt-only partial"
        );
        assert!(
            !prod.contains("tick_spacing: 200"),
            "must not hardcode config id=0 tick 200"
        );
        assert!(prod.contains("get_launched_token"));
    }

    #[test]
    fn receipt_followup_without_get_launched_token_is_none() {
        assert!(full_snapshot_from_followup(None).is_none());
        let full = LaunchSnapshot {
            token: token(),
            curve: curve(),
            pair_token: Address::ZERO,
            pool_fee: 0,
            tick_spacing: 200,
        };
        assert_eq!(full_snapshot_from_followup(Some(full)), Some(full));
    }

    #[test]
    fn token_launched_ignores_other_factory() {
        let mut data = vec![0u8; 32];
        data[12..32].copy_from_slice(Address::ZERO.as_slice());
        assert!(decode_token_launched(
            Address::from([1u8; 20]),
            factory(),
            &[
                TOKEN_LAUNCHED_TOPIC0,
                token().into_word(),
                curve().into_word(),
                Address::from([9u8; 20]).into_word(),
            ],
            &data,
        )
        .is_none());
    }
}
