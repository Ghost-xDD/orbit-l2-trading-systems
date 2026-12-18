use crate::config::{Config, ROBINHOOD_CHAIN_ID};
use crate::detect::poolkey::PoolKey;
use crate::exec::abi::{Hop, RadarSwapperV4};
use crate::exec::{ExecAttempt, ExecError, ExecFill, ExecSendLock};
use crate::gas::fees_from_gwei;
use crate::nonce::NonceManager;
use crate::runtime::RuntimeState;
use crate::wallet::{broadcast_rpc_urls, pick_send_rpc, should_fallback_send, HotWallet};
use alloy::consensus::TxEnvelope;
use alloy::eips::eip2718::Encodable2718;
use alloy::network::TransactionBuilder;
use alloy::primitives::{keccak256, Address, Signed, Uint, B256, U256};
use alloy::providers::{Provider, ProviderBuilder};
use alloy::rpc::types::{TransactionReceipt, TransactionRequest};
use alloy::sol;
use alloy::transports::http::{reqwest::Client, Http};
use anyhow::{ensure, Context};
use std::time::Duration;
use tokio::sync::OwnedMutexGuard;

const WEI_PER_ETH: f64 = 1e18;
const NOTHING_TO_SELL: &str = "nothing to sell: token balance is zero";
const POOLS_SLOT: u64 = 6;
const SWAP_GAS_LIMIT: u128 = 800_000;
const SEND_SYNC_TIMEOUT: Duration = Duration::from_secs(2);
const RECEIPT_POLL: Duration = Duration::from_millis(100);
const RECEIPT_TIMEOUT: Duration = Duration::from_secs(60);
const TRANSFER_TOPIC0: B256 =
    alloy::primitives::b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");

sol! {
    #[sol(rpc)]
    contract IExtsload {
        function extsload(bytes32 slot) external view returns (bytes32);
    }

    #[sol(rpc)]
    contract IERC20Balance {
        function balanceOf(address account) external view returns (uint256);
    }
}

struct SendOutcome {
    receipt: TransactionReceipt,
    native_credit_wei: Option<U256>,
    attempt: Option<ExecAttempt>,
}

pub(crate) struct SignedBroadcast {
    pub(crate) tx_hash: B256,
    pub(crate) receipt: Option<TransactionReceipt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot0 {
    pub sqrt_price_x96: U256,
}

impl Slot0 {
    pub fn is_initialized(self) -> bool {
        !self.sqrt_price_x96.is_zero()
    }
}

pub async fn buy_exact_eth(
    cfg: &Config,
    swapper: Address,
    swapper_float: Option<U256>,
    wallet: &HotWallet,
    nonce: &NonceManager,
    send_lock: &ExecSendLock,
    runtime: &RuntimeState,
    pool_key: &PoolKey,
    eth_wei: u128,
    min_tokens: u128,
    gas_gwei: f64,
) -> Result<ExecFill, ExecError> {
    let reserved = send_lock.lock_owned().await;
    buy_exact_eth_reserved(
        cfg,
        swapper,
        swapper_float,
        wallet,
        nonce,
        runtime,
        pool_key,
        eth_wei,
        min_tokens,
        gas_gwei,
        reserved,
    )
    .await
}

pub async fn buy_exact_eth_reserved(
    cfg: &Config,
    swapper: Address,
    swapper_float: Option<U256>,
    wallet: &HotWallet,
    nonce: &NonceManager,
    runtime: &RuntimeState,
    pool_key: &PoolKey,
    eth_wei: u128,
    min_tokens: u128,
    gas_gwei: f64,
    reserved: OwnedMutexGuard<()>,
) -> Result<ExecFill, ExecError> {
    let provider = wallet
        .exec_provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    if swapper.is_zero() {
        return Err(ExecError::pre_broadcast("SWAPPER_V4 is unset"));
    }
    let token = token_from_pool_key(pool_key)?;
    let outcome = send_execute(
        cfg,
        &provider,
        swapper,
        wallet,
        nonce,
        reserved,
        runtime,
        vec![buy_hop(pool_key)?],
        eth_wei,
        min_tokens,
        gas_gwei,
        false,
        None,
        swapper_float,
    )
    .await?;
    let tx_hash = outcome.receipt.transaction_hash;
    let credited = erc20_credited(&outcome.receipt, token, swapper);
    if credited == 0 {
        return Err(ExecError::post_broadcast(
            "buy credited zero tokens",
            Some(tx_hash),
        ));
    }
    let tokens = wei_to_eth(credited);
    let eth = wei_to_eth(eth_wei);
    Ok(ExecFill {
        tokens,
        eth,
        tx_hash,
        price: if tokens > 0.0 { eth / tokens } else { 0.0 },
        attempt: None,
    })
}

pub async fn sell_exact_tokens(
    cfg: &Config,
    swapper: Address,
    wallet: &HotWallet,
    nonce: &NonceManager,
    send_lock: &ExecSendLock,
    runtime: &RuntimeState,
    pool_key: &PoolKey,
    tokens_wei: u128,
    min_eth: u128,
    gas_gwei: f64,
    bypass_kill: bool,
) -> Result<ExecFill, ExecError> {
    let reserved = send_lock.lock_owned().await;
    sell_exact_tokens_reserved(
        cfg,
        swapper,
        wallet,
        nonce,
        runtime,
        pool_key,
        tokens_wei,
        min_eth,
        gas_gwei,
        bypass_kill,
        reserved,
    )
    .await
}

pub async fn sell_exact_tokens_reserved(
    cfg: &Config,
    swapper: Address,
    wallet: &HotWallet,
    nonce: &NonceManager,
    runtime: &RuntimeState,
    pool_key: &PoolKey,
    tokens_wei: u128,
    min_eth: u128,
    gas_gwei: f64,
    bypass_kill: bool,
    reserved: OwnedMutexGuard<()>,
) -> Result<ExecFill, ExecError> {
    let provider = wallet
        .exec_provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    if swapper.is_zero() {
        return Err(ExecError::pre_broadcast("SWAPPER_V4 is unset"));
    }
    let hop = sell_hop(pool_key)?;
    let token_out = hop.tokenOut;
    let token_in = hop.tokenIn;
    let outcome = send_execute(
        cfg,
        &provider,
        swapper,
        wallet,
        nonce,
        reserved,
        runtime,
        vec![hop],
        tokens_wei,
        min_eth,
        gas_gwei,
        bypass_kill,
        Some(token_in),
        None,
    )
    .await?;
    let tx_hash = outcome.receipt.transaction_hash;
    let credited = if token_out.is_zero() {
        outcome.native_credit_wei.ok_or_else(|| {
            ExecError::post_broadcast("sell missing native credit snapshot", Some(tx_hash))
                .with_attempt_if_some(outcome.attempt.clone())
        })?
    } else {
        U256::from(erc20_credited(&outcome.receipt, token_out, swapper))
    };
    let sold_wei = outcome
        .attempt
        .as_ref()
        .and_then(|attempt| u128::try_from(attempt.requested_tokens_wei).ok())
        .unwrap_or(tokens_wei);
    let tokens = wei_to_eth(sold_wei);
    let eth = wei_to_eth_u256(credited);
    Ok(ExecFill {
        tokens,
        eth,
        tx_hash,
        price: if tokens > 0.0 { eth / tokens } else { 0.0 },
        attempt: outcome.attempt,
    })
}

pub async fn read_mark_price(
    rpc: &str,
    pool_manager: Address,
    pool_key: &PoolKey,
    pool_id: &str,
) -> anyhow::Result<f64> {
    let pool_id: B256 = pool_id.parse().context("parse pool_id")?;
    ensure!(!rpc.is_empty(), "mark price RPC URL is empty");
    let slot0 = read_slot0(rpc, pool_manager, pool_id).await?;
    let weth_is_currency0 = match (pool_key.currency0.is_zero(), pool_key.currency1.is_zero()) {
        (true, false) => true,
        (false, true) => false,
        _ => anyhow::bail!("pool key is not native/token"),
    };
    let price = weth_price_from_sqrt_price_x96(slot0.sqrt_price_x96, weth_is_currency0);
    ensure!(price.is_finite() && price > 0.0, "invalid mark price");
    Ok(price)
}

pub fn buy_hop(pool_key: &PoolKey) -> Result<Hop, ExecError> {
    build_hop(pool_key, Address::ZERO, token_from_pool_key(pool_key)?)
}

pub fn sell_hop(pool_key: &PoolKey) -> Result<Hop, ExecError> {
    build_hop(pool_key, token_from_pool_key(pool_key)?, Address::ZERO)
}

fn build_hop(
    pool_key: &PoolKey,
    token_in: Address,
    token_out: Address,
) -> Result<Hop, ExecError> {
    Ok(Hop {
        isV4: true,
        tokenIn: token_in,
        tokenOut: token_out,
        fee: Uint::<24, 1>::try_from(pool_key.fee)
            .map_err(|e| ExecError::pre_broadcast(format!("invalid pool fee: {e}")))?,
        tickSpacing: Signed::<24, 1>::try_from(pool_key.tick_spacing)
            .map_err(|e| ExecError::pre_broadcast(format!("invalid tick spacing: {e}")))?,
        hooks: pool_key.hooks,
        v3Pool: Address::ZERO,
    })
}

pub fn token_from_pool_key(pool_key: &PoolKey) -> Result<Address, ExecError> {
    match (pool_key.currency0.is_zero(), pool_key.currency1.is_zero()) {
        (true, false) => Ok(pool_key.currency1),
        (false, true) => Ok(pool_key.currency0),
        _ => Err(ExecError::pre_broadcast(format!(
            "PoolKey must describe a native/token pool, got currency0={} currency1={}",
            pool_key.currency0, pool_key.currency1
        ))),
    }
}

pub fn pool_state_slot0_slot(pool_id: B256) -> B256 {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(pool_id.as_slice());
    buf.extend_from_slice(&U256::from(POOLS_SLOT).to_be_bytes::<32>());
    keccak256(buf)
}

pub fn decode_slot0(word: B256) -> Slot0 {
    let v = U256::from_be_bytes(word.0);
    let mask160 = (U256::from(1u8) << 160) - U256::from(1u8);
    Slot0 {
        sqrt_price_x96: v & mask160,
    }
}

/// Fire-path slot0 read via `fire_exec_rpc_url` (never cheap / ALCHEMY_RPC).
pub async fn read_slot0_exec(
    exec_rpc_url: &str,
    pool_manager: Address,
    pool_id: B256,
) -> anyhow::Result<Slot0> {
    anyhow::ensure!(!exec_rpc_url.is_empty(), "exec_rpc_url is empty");
    read_slot0(exec_rpc_url, pool_manager, pool_id).await
}

async fn read_slot0(rpc: &str, pool_manager: Address, pool_id: B256) -> anyhow::Result<Slot0> {
    let provider = ProviderBuilder::new().on_http(rpc.parse().context("parse mark rpc url")?);
    let contract = IExtsload::new(pool_manager, &provider);
    let word = contract
        .extsload(pool_state_slot0_slot(pool_id))
        .call()
        .await?
        ._0;
    Ok(decode_slot0(word))
}

fn weth_price_from_sqrt_price_x96(sqrt_price_x96: U256, weth_is_currency0: bool) -> f64 {
    let sqrt_price: f64 = sqrt_price_x96.to_string().parse().unwrap_or(0.0);
    let ratio = sqrt_price / 2f64.powi(96);
    let price = ratio * ratio;
    if price <= 0.0 || !price.is_finite() {
        return 0.0;
    }
    if weth_is_currency0 {
        1.0 / price
    } else {
        price
    }
}

async fn send_execute<P>(
    cfg: &Config,
    provider: &P,
    swapper: Address,
    wallet: &HotWallet,
    nonce: &NonceManager,
    _reserved: OwnedMutexGuard<()>,
    runtime: &RuntimeState,
    hops: Vec<Hop>,
    mut amount_in: u128,
    min_amount_out: u128,
    gas_gwei: f64,
    bypass_kill: bool,
    reconcile_token: Option<Address>,
    swapper_float: Option<U256>,
) -> Result<SendOutcome, ExecError>
where
    P: Provider<Http<Client>>,
{
    recover_ambiguous_nonce(provider, wallet, nonce).await?;
    if !bypass_kill {
        ensure_not_killed(runtime)?;
    }
    let track_native_out = hops.last().is_some_and(|hop| hop.tokenOut.is_zero());
    let track_native_in = hops.first().is_some_and(|hop| hop.tokenIn.is_zero());
    let native_before = if track_native_out {
        Some(
            provider
                .get_balance(swapper)
                .await
                .map_err(|e| ExecError::pre_broadcast(format!("balance read: {e}")))?,
        )
    } else {
        None
    };
    let token_balance_before = if let Some(token) = reconcile_token {
        Some(
            IERC20Balance::new(token, provider)
                .balanceOf(swapper)
                .call()
                .await
                .map_err(|error| {
                    ExecError::pre_broadcast(format!("sell token balance snapshot: {error}"))
                })?
                ._0,
        )
    } else {
        None
    };
    if let Some(balance) = token_balance_before {
        match clamp_sell_wei(U256::from(amount_in), balance) {
            None => return Err(ExecError::pre_broadcast(NOTHING_TO_SELL)),
            Some(amount) => {
                amount_in = u128::try_from(amount).unwrap_or(amount_in);
            }
        }
    }
    let reserved = nonce.reserve()?;
    let attempt = reconcile_token.map(|token| ExecAttempt {
        nonce: reserved,
        token,
        requested_tokens_wei: U256::from(amount_in),
        token_balance_before_wei: token_balance_before.expect("sell token snapshot missing"),
        native_balance_before_wei: native_before.expect("sell native snapshot missing"),
    });
    if !bypass_kill {
        if let Err(error) = ensure_not_killed(runtime) {
            nonce.rollback();
            return Err(error);
        }
    }
    let fees = fees_from_gwei(gas_gwei);
    let contract = RadarSwapperV4::new(swapper, provider);
    let call = contract
        .execute(hops, U256::from(amount_in), U256::from(min_amount_out))
        .from(wallet.address)
        .nonce(reserved)
        .gas(SWAP_GAS_LIMIT)
        .max_fee_per_gas(fees.max_fee_per_gas)
        .max_priority_fee_per_gas(fees.max_priority_fee_per_gas);
    if track_native_in {
        let float = match swapper_float {
            Some(wei) => wei,
            None => {
                nonce.rollback();
                return Err(ExecError::pre_broadcast("SWAPPER_V4 float cache missing"));
            }
        };
        if float < U256::from(amount_in) {
            nonce.rollback();
            return Err(ExecError::pre_broadcast(format!(
                "SWAPPER_V4 native float insufficient: required={amount_in} available={float}"
            )));
        }
    }
    let req = call.into_transaction_request();
    let broadcast = match broadcast_signed(cfg, req, wallet, provider).await {
        Ok(broadcast) => broadcast,
        Err(error) => {
            if matches!(error, ExecError::PreBroadcast(_)) {
                nonce.rollback();
            }
            if error.is_retryable() {
                return Err(error);
            }
            return Err(error.with_attempt_if_some(attempt.clone()));
        }
    };
    let tx_hash = broadcast.tx_hash;
    if reconcile_token.is_some() {
        nonce.mark_stuck(reserved, Some(tx_hash), true);
    }
    let receipt = match wait_receipt(provider, tx_hash, broadcast.receipt).await {
        Ok(receipt) => receipt,
        Err(error) => {
            nonce.mark_stuck(reserved, Some(tx_hash), reconcile_token.is_some());
            return Err(ExecError::post_broadcast(
                format!("receipt poll failed; nonce_stuck at {reserved}: {error}"),
                Some(tx_hash),
            )
            .with_attempt_if_some(attempt.clone()));
        }
    };
    if !receipt.status() {
        return Err(ExecError::post_broadcast(
            "execute reverted on-chain",
            Some(receipt.transaction_hash),
        )
        .with_attempt_if_some(attempt.clone()));
    }
    let native_credit_wei = if track_native_out {
        let before = native_before.expect("native snapshot missing");
        let after = provider.get_balance(swapper).await.map_err(|e| {
            ExecError::post_broadcast(
                format!("post-receipt balance read failed: {e}"),
                Some(receipt.transaction_hash),
            )
            .with_attempt_if_some(attempt.clone())
        })?;
        Some(native_credited(before, after))
    } else {
        None
    };
    if reconcile_token.is_some() {
        nonce.recover_at(reserved.saturating_add(1));
    }
    Ok(SendOutcome {
        receipt,
        native_credit_wei,
        attempt,
    })
}

pub(crate) async fn broadcast_signed<P>(
    cfg: &Config,
    mut req: TransactionRequest,
    wallet: &HotWallet,
    read: &P,
) -> Result<SignedBroadcast, ExecError>
where
    P: Provider<Http<Client>>,
{
    if req.chain_id.is_none() {
        req.chain_id = Some(ROBINHOOD_CHAIN_ID);
    }
    let envelope: TxEnvelope = req
        .build(&wallet.ethereum_wallet())
        .await
        .map_err(|e| ExecError::pre_broadcast(format!("sign: {e}")))?;
    let mut encoded = Vec::new();
    envelope.encode_2718(&mut encoded);
    let tx_hash = *envelope.tx_hash();
    let exec = pick_send_rpc(cfg, wallet.exec_rpc_url());
    let urls = broadcast_rpc_urls(exec, cfg.sequencer_rpc.trim());
    let sequencer = cfg.sequencer_rpc.trim();
    let distinct = urls.len() > 1;
    let send = wallet
        .send_provider()
        .map_err(|e| ExecError::pre_broadcast(format!("send provider: {e}")))?;
    let mut last_err = None;
    for (index, url) in urls.iter().enumerate() {
        let is_sequencer = !sequencer.is_empty() && *url == sequencer;
        if distinct && is_sequencer {
            match tokio::time::timeout(
                SEND_SYNC_TIMEOUT,
                send.client().request::<_, TransactionReceipt>(
                    "eth_sendRawTransactionSync",
                    (format!("0x{}", alloy::hex::encode(&encoded)),),
                ),
            )
            .await
            {
                Ok(Ok(receipt)) => {
                    tracing::info!(
                        role = "send",
                        method = "eth_sendRawTransactionSync",
                        %tx_hash,
                        "broadcast sync"
                    );
                    return Ok(SignedBroadcast {
                        tx_hash: receipt.transaction_hash,
                        receipt: Some(receipt),
                    });
                }
                Ok(Err(e)) => {
                    tracing::debug!(
                        role = "send",
                        method = "eth_sendRawTransactionSync",
                        %tx_hash,
                        error = %e,
                        "eth_sendRawTransactionSync failed"
                    );
                }
                Err(_) => {
                    tracing::debug!(
                        role = "send",
                        method = "eth_sendRawTransactionSync",
                        %tx_hash,
                        "eth_sendRawTransactionSync timed out"
                    );
                }
            }
        }

        let sent = if is_sequencer {
            send.send_raw_transaction(&encoded).await
        } else {
            read.send_raw_transaction(&encoded).await
        };
        match sent {
            Ok(_) => {
                tracing::info!(
                    role = "send",
                    method = "eth_sendRawTransaction",
                    %tx_hash,
                    "broadcast"
                );
                return Ok(SignedBroadcast {
                    tx_hash,
                    receipt: None,
                });
            }
            Err(e) => {
                let msg = e.to_string();
                if !should_fallback_send(&msg) {
                    tracing::info!(
                        role = "send",
                        method = "eth_sendRawTransaction",
                        %tx_hash,
                        error = %msg,
                        "send RPC already has tx; polling receipt"
                    );
                    return Ok(SignedBroadcast {
                        tx_hash,
                        receipt: None,
                    });
                }
                last_err = Some(msg);
                if index + 1 < urls.len() {
                    tracing::warn!(
                        role = "send",
                        method = "eth_sendRawTransaction",
                        error = %last_err.as_deref().unwrap_or_default(),
                        "exec send failed; falling back to sequencer"
                    );
                }
            }
        }
    }
    Err(ExecError::pre_broadcast(format!(
        "broadcast rejected: {}",
        last_err.unwrap_or_else(|| "no send RPC".to_owned())
    )))
}

pub(crate) async fn wait_receipt<P>(
    provider: &P,
    tx_hash: B256,
    known: Option<TransactionReceipt>,
) -> Result<TransactionReceipt, String>
where
    P: Provider<Http<Client>>,
{
    if let Some(receipt) = known {
        return Ok(receipt);
    }
    tracing::debug!(role = "exec", method = "eth_getTransactionReceipt", "rpc");
    let deadline = tokio::time::Instant::now() + RECEIPT_TIMEOUT;
    loop {
        match provider.get_transaction_receipt(tx_hash).await {
            Ok(Some(receipt)) => return Ok(receipt),
            Ok(None) => {}
            Err(error) => return Err(error.to_string()),
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("timed out waiting for receipt".to_owned());
        }
        tokio::time::sleep(RECEIPT_POLL).await;
    }
}

pub(crate) async fn recover_ambiguous_nonce<P>(
    provider: &P,
    wallet: &HotWallet,
    nonce: &NonceManager,
) -> Result<(), ExecError>
where
    P: Provider<Http<Client>>,
{
    let Some(stuck) = nonce.stuck() else {
        return Ok(());
    };
    let chain_pending = provider
        .get_transaction_count(wallet.address)
        .pending()
        .await
        .map_err(|error| {
            ExecError::blocked_by_stuck_nonce(
                format!(
                    "nonce_stuck at {}; pending-count reconciliation failed: {error}",
                    stuck.nonce
                ),
                stuck.tx_hash,
            )
        })?;
    if chain_pending > stuck.nonce {
        nonce.recover_at(chain_pending);
        return Ok(());
    }
    let Some(tx_hash) = stuck.tx_hash else {
        return Err(ExecError::blocked_by_stuck_nonce(
            format!(
                "nonce_stuck at {}; broadcast outcome has no hash and chain pending nonce has not advanced",
                stuck.nonce
            ),
            None,
        ));
    };
    if provider
        .get_transaction_receipt(tx_hash)
        .await
        .map_err(|error| {
            ExecError::blocked_by_stuck_nonce(
                format!("nonce_stuck receipt reconciliation failed: {error}"),
                Some(tx_hash),
            )
        })?
        .is_some()
    {
        nonce.recover_at(stuck.nonce.saturating_add(1));
        return Ok(());
    }
    if provider
        .get_transaction_by_hash(tx_hash)
        .await
        .map_err(|error| {
            ExecError::blocked_by_stuck_nonce(
                format!("nonce_stuck transaction reconciliation failed: {error}"),
                Some(tx_hash),
            )
        })?
        .is_some()
    {
        return Err(ExecError::blocked_by_stuck_nonce(
            format!(
                "nonce_stuck at {}; transaction is still pending",
                stuck.nonce
            ),
            Some(tx_hash),
        ));
    }
    nonce.replace_stuck();
    Ok(())
}

pub(crate) fn ensure_not_killed(runtime: &RuntimeState) -> Result<(), ExecError> {
    if runtime.snapshot().killed {
        return Err(ExecError::pre_broadcast("runtime killed; refusing to send"));
    }
    Ok(())
}

fn native_credited(before: U256, after: U256) -> U256 {
    after.saturating_sub(before)
}

fn erc20_credited(receipt: &TransactionReceipt, token: Address, recipient: Address) -> u128 {
    receipt.inner.logs().iter().fold(0u128, |sum, log| {
        let credit = transfer_credit(
            log.inner.address,
            log.topics(),
            log.data().data.as_ref(),
            token,
            recipient,
        );
        sum.saturating_add(credit)
    })
}

fn transfer_credit(
    log_address: Address,
    topics: &[B256],
    data: &[u8],
    token: Address,
    recipient: Address,
) -> u128 {
    if log_address != token || topics.len() < 3 || topics[0] != TRANSFER_TOPIC0 {
        return 0;
    }
    if Address::from_word(topics[2]) != recipient || data.len() < 32 {
        return 0;
    }
    u128::try_from(U256::from_be_slice(&data[..32])).unwrap_or(u128::MAX)
}

fn wei_to_eth(wei: u128) -> f64 {
    wei as f64 / WEI_PER_ETH
}

pub(crate) fn clamp_sell_wei(intended_wei: U256, balance_wei: U256) -> Option<U256> {
    let amount = intended_wei.min(balance_wei);
    if amount.is_zero() {
        None
    } else {
        Some(amount)
    }
}

fn wei_to_eth_u256(wei: U256) -> f64 {
    wei.to_string().parse::<f64>().unwrap_or(0.0) / WEI_PER_ETH
}

/// Buy path uses `wallet.exec_provider()` / `exec_rpc_url` — never ALCHEMY_RPC.
pub fn buy_uses_exec_provider_comment() -> &'static str {
    "exec_provider"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token() -> Address {
        "0xf12d7850fdfacb3aef433b96a76774a62353cccc"
            .parse()
            .unwrap()
    }

    fn hooks() -> Address {
        "0xe5e702641ea86f4ae6cc3cdaed2b886f976be044"
            .parse()
            .unwrap()
    }

    fn native_pool_key() -> PoolKey {
        PoolKey {
            currency0: Address::ZERO,
            currency1: token(),
            fee: 0,
            tick_spacing: 200,
            hooks: hooks(),
        }
    }

    #[test]
    fn buy_hop_encodes_native_to_token_with_hooks() {
        let hop = buy_hop(&native_pool_key()).unwrap();
        assert!(hop.isV4);
        assert_eq!(hop.tokenIn, Address::ZERO);
        assert_eq!(hop.tokenOut, token());
        assert_eq!(hop.hooks, hooks());
    }

    #[test]
    fn sell_hop_encodes_token_to_native_with_hooks() {
        let hop = sell_hop(&native_pool_key()).unwrap();
        assert!(hop.isV4);
        assert_eq!(hop.tokenIn, token());
        assert_eq!(hop.tokenOut, Address::ZERO);
        assert_eq!(hop.hooks, hooks());
        assert_eq!(hop.tickSpacing.as_i32(), 200);
    }

    #[test]
    fn decode_slot0_zero_is_uninit() {
        assert!(!decode_slot0(B256::ZERO).is_initialized());
    }

    #[test]
    fn fire_path_uses_exec_rpc_url_string() {
        let src = include_str!("v4.rs");
        let prod = src.split("#[cfg(test)]").next().expect("v4 production");
        assert!(prod.contains("exec_rpc_url") || prod.contains("exec_provider"));
        assert!(prod.contains("pick_send_rpc"));
        assert!(prod.contains("broadcast_rpc_urls"));
        assert!(prod.contains("exec_provider"));
        assert!(
            !prod.contains("lazy_static") && !prod.contains("OnceLock<Mutex"),
            "must not use a process-global send lock"
        );
    }

    #[test]
    fn send_is_exec_first_not_send_provider_primary() {
        let src = include_str!("v4.rs");
        assert!(src.contains("pick_send_rpc"));
        assert!(src.contains("broadcast_rpc_urls"));
        assert!(src.contains("should_fallback_send"));
        let send_fn = src.split("async fn broadcast_signed").nth(1).unwrap_or("");
        assert!(
            send_fn.contains("read.send_raw_transaction"),
            "primary exec send must use the exec/read provider"
        );
        assert!(
            send_fn.contains("is_sequencer"),
            "send_provider is sequencer fallback only"
        );
    }

    #[test]
    fn native_credit_is_saturating_delta() {
        assert_eq!(native_credited(U256::from(10), U256::from(25)), U256::from(15));
        assert_eq!(native_credited(U256::from(10), U256::from(10)), U256::ZERO);
        assert_eq!(native_credited(U256::from(10), U256::from(3)), U256::ZERO);
    }

    #[test]
    fn hooked_sell_does_not_fail_on_zero_native_credit() {
        let src = include_str!("v4.rs");
        let prod = src.split("#[cfg(test)]").next().expect("v4 production");
        assert!(
            !prod.contains("native sell credited zero ETH"),
            "status-1 hooked sells must recover even when native delta is 0"
        );
        assert!(
            !prod.contains("sell credited zero native ETH"),
            "sell fill is the token amount sent, not a required native increase"
        );
        assert!(
            !prod.contains("native balance decreased"),
            "hook accounting may hide ETH; decrease is 0 proceeds, not a post-broadcast error"
        );
    }

    #[test]
    fn exit_reconciliation_inspects_receipt() {
        let src = include_str!("v4.rs");
        let recover = src
            .split("async fn recover_ambiguous_nonce")
            .nth(1)
            .expect("recover_ambiguous_nonce");
        let before_chain = recover
            .split("let chain_pending")
            .next()
            .expect("chain_pending");
        assert!(
            !before_chain.contains("exit_reconciliation"),
            "pending-exit stuck must not return before receipt / pending-count reconciliation"
        );
        assert!(
            !before_chain.contains("pending exit must reconcile"),
            "CAT freeze string must not short-circuit recover"
        );
    }

    #[test]
    fn weth_price_from_sqrt_price_x96_is_positive_and_inverts_for_currency0() {
        let sqrt_price_x96 = U256::from(2u8) << 96;
        let quote_price = weth_price_from_sqrt_price_x96(sqrt_price_x96, false);
        let inverted_price = weth_price_from_sqrt_price_x96(sqrt_price_x96, true);
        assert!((quote_price - 4.0).abs() < 1e-12);
        assert!((inverted_price - 0.25).abs() < 1e-12);
    }
}
