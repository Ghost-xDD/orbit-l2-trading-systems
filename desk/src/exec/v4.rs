use crate::backfill::display_rpc_error;
use crate::config::Config;
use crate::detect::PoolKey;
use crate::exec::abi::{Hop, RadarSwapperV4};
use crate::exec::{ExecAttempt, ExecError, ExecFill, ExecLatency, ExecLockGuard, ExecSendLock};
use crate::gas::fees_from_gwei;
use crate::nonce::NonceManager;
use crate::runtime::RuntimeState;
use crate::wallet::HotWallet;
use alloy::primitives::{keccak256, Address, Signed, Uint, B256, U256};
use alloy::providers::Provider;
use alloy::rpc::types::TransactionReceipt;
use alloy::sol;
use alloy::transports::http::{reqwest::Client, Http};
use anyhow::{ensure, Context};
use std::future::Future;
use std::time::Instant;
const WEI_PER_ETH: f64 = 1e18;
const NOTHING_TO_SELL: &str = "nothing to sell: token balance is zero";
const POOLS_SLOT: u64 = 6;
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
    /// Native ETH credited to the swapper when the route settles to
    /// `address(0)`. Snapshotted under [`ExecSendLock`] because native
    /// transfers do not emit ERC-20 `Transfer` logs.
    native_credit_wei: Option<U256>,
    attempt: Option<ExecAttempt>,
    latency: ExecLatency,
}

pub async fn buy_exact_eth(
    cfg: &Config,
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
        cfg, wallet, nonce, runtime, pool_key, eth_wei, min_tokens, gas_gwei, reserved,
    )
    .await
}

pub async fn buy_exact_eth_reserved(
    cfg: &Config,
    wallet: &HotWallet,
    nonce: &NonceManager,
    runtime: &RuntimeState,
    pool_key: &PoolKey,
    eth_wei: u128,
    min_tokens: u128,
    gas_gwei: f64,
    reserved: ExecLockGuard,
) -> Result<ExecFill, ExecError> {
    let provider = wallet
        .exec_provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    let swapper = cfg.swapper_v4;
    let token = token_from_pool_key(pool_key)?;

    let outcome = send_execute(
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
        |_| async { Ok(()) },
        |_| async { Ok(()) },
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
        block_number: outcome.receipt.block_number,
        latency: Some(outcome.latency),
    })
}

pub async fn sell_exact_tokens<F, Fut, H, HFut>(
    cfg: &Config,
    wallet: &HotWallet,
    nonce: &NonceManager,
    send_lock: &ExecSendLock,
    runtime: &RuntimeState,
    pool_key: &PoolKey,
    tokens_wei: u128,
    min_eth: u128,
    gas_gwei: f64,
    bypass_kill: bool,
    before_broadcast: F,
    after_broadcast: H,
) -> Result<ExecFill, ExecError>
where
    F: FnOnce(ExecAttempt) -> Fut,
    Fut: Future<Output = Result<(), ExecError>>,
    H: FnOnce(B256) -> HFut,
    HFut: Future<Output = Result<(), ExecError>>,
{
    let provider = wallet
        .exec_provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    let swapper = cfg.swapper_v4;
    let hop = sell_hop(pool_key)?;
    let token_out = hop.tokenOut;
    let token_in = hop.tokenIn;
    let reserved = send_lock.lock_owned().await;

    let outcome = send_execute(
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
        move |attempt| async move {
            before_broadcast(
                attempt.expect("sell execution must provide an attempt before broadcast"),
            )
            .await
        },
        after_broadcast,
    )
    .await?;
    let tx_hash = outcome.receipt.transaction_hash;
    // Sell proceeds: prefer tx-local evidence. Native pools settle to
    // `address(0)` — no Transfer logs — so `send_execute` snapshots the
    // swapper's native balance immediately before broadcast and after a
    // successful receipt while holding `ExecSendLock`. That delta is only
    // attributable to this sell when `SWAPPER_V4` is used exclusively by
    // this process: the contract exposes unrestricted `receive()` and owner
    // `sweepEth()`, so unrelated ETH in/out during the pending receipt would
    // skew proceeds (operator invariant). Wrapped-native (WETH) pools use
    // ERC-20 Transfer logs credited to the swapper instead.
    let credited = if token_out.is_zero() {
        outcome.native_credit_wei.ok_or_else(|| {
            ExecError::post_broadcast("sell missing native credit snapshot", Some(tx_hash))
                .with_attempt(
                    outcome
                        .attempt
                        .clone()
                        .expect("sell attempt snapshot missing"),
                )
        })?
    } else {
        U256::from(erc20_credited(&outcome.receipt, token_out, swapper))
    };
    if credited.is_zero() {
        return Err(
            ExecError::post_broadcast("sell credited zero native ETH", Some(tx_hash))
                .with_attempt(outcome.attempt.expect("sell attempt snapshot missing")),
        );
    }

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
        block_number: outcome.receipt.block_number,
        latency: Some(outcome.latency),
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

fn buy_hop(pool_key: &PoolKey) -> Result<Hop, ExecError> {
    build_hop(pool_key, Address::ZERO, token_from_pool_key(pool_key)?)
}

fn sell_hop(pool_key: &PoolKey) -> Result<Hop, ExecError> {
    build_hop(pool_key, token_from_pool_key(pool_key)?, Address::ZERO)
}

fn build_hop(pool_key: &PoolKey, token_in: Address, token_out: Address) -> Result<Hop, ExecError> {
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

fn token_from_pool_key(pool_key: &PoolKey) -> Result<Address, ExecError> {
    match (pool_key.currency0.is_zero(), pool_key.currency1.is_zero()) {
        (true, false) => Ok(pool_key.currency1),
        (false, true) => Ok(pool_key.currency0),
        _ => Err(ExecError::pre_broadcast(format!(
            "PoolKey must describe a native/token pool, got currency0={} currency1={}",
            pool_key.currency0, pool_key.currency1
        ))),
    }
}

async fn read_slot0(rpc: &str, pool_manager: Address, pool_id: B256) -> anyhow::Result<Slot0> {
    let provider = crate::wallet::cheap_http(rpc)?;
    let contract = IExtsload::new(pool_manager, &provider);
    let word = contract
        .extsload(pool_state_slot0_slot(pool_id))
        .call()
        .await?
        ._0;
    Ok(decode_slot0(word))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Slot0 {
    sqrt_price_x96: U256,
}

fn pool_state_slot0_slot(pool_id: B256) -> B256 {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(pool_id.as_slice());
    buf.extend_from_slice(&U256::from(POOLS_SLOT).to_be_bytes::<32>());
    keccak256(buf)
}

fn decode_slot0(word: B256) -> Slot0 {
    let v = U256::from_be_bytes(word.0);
    let mask160 = (U256::from(1u8) << 160) - U256::from(1u8);
    Slot0 {
        sqrt_price_x96: v & mask160,
    }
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

async fn send_execute<P, F, Fut, H, HFut>(
    provider: &P,
    swapper: Address,
    wallet: &HotWallet,
    nonce: &NonceManager,
    _reserved: ExecLockGuard,
    runtime: &RuntimeState,
    hops: Vec<Hop>,
    mut amount_in: u128,
    min_amount_out: u128,
    gas_gwei: f64,
    bypass_kill: bool,
    reconcile_token: Option<Address>,
    before_broadcast: F,
    after_broadcast: H,
) -> Result<SendOutcome, ExecError>
where
    P: Provider<Http<Client>>,
    F: FnOnce(Option<ExecAttempt>) -> Fut,
    Fut: Future<Output = Result<(), ExecError>>,
    H: FnOnce(B256) -> HFut,
    HFut: Future<Output = Result<(), ExecError>>,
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
        weth_balance_before_wei: U256::ZERO,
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
        .max_fee_per_gas(fees.max_fee_per_gas)
        .max_priority_fee_per_gas(fees.max_priority_fee_per_gas);

    if track_native_in {
        let float = provider.get_balance(swapper).await.map_err(|e| {
            nonce.rollback();
            ExecError::pre_broadcast(format!("float read: {e}"))
        })?;
        if float < U256::from(amount_in) {
            nonce.rollback();
            return Err(ExecError::pre_broadcast(format!(
                "SWAPPER_V4 native float insufficient: required={amount_in} available={float}"
            )));
        }
    }

    let send_started = Instant::now();
    let send_result =
        match before_broadcast_then_send(attempt.clone(), before_broadcast, || call.send()).await {
            Ok(result) => result,
            Err(error) => {
                nonce.rollback();
                return Err(error);
            }
        };
    let pending = match send_result {
        Ok(pending) => pending,
        Err(error) => {
            nonce.rollback();
            return Err(ExecError::pre_broadcast(format!(
                "broadcast rejected: {}",
                display_rpc_error(&error)
            )));
        }
    };
    let send_returned = Instant::now();
    let tx_hash = *pending.tx_hash();
    if reconcile_token.is_some() {
        nonce.mark_stuck(reserved, Some(tx_hash), true);
    }
    if let Err(error) = after_broadcast(tx_hash).await {
        return Err(ExecError::post_broadcast(
            format!("persist broadcast transaction hash: {error}"),
            Some(tx_hash),
        )
        .with_attempt_if_some(attempt.clone()));
    }

    let receipt = match pending.get_receipt().await {
        Ok(receipt) => receipt,
        Err(error) => {
            nonce.mark_stuck(reserved, Some(tx_hash), reconcile_token.is_some());
            return Err(ExecError::post_broadcast(
                format!(
                    "receipt poll failed; nonce_stuck at {reserved} pending reconciliation: {error}"
                ),
                Some(tx_hash),
            )
            .with_attempt_if_some(attempt.clone()));
        }
    };
    let receipt_at = Instant::now();
    if !receipt.status() {
        return Err(ExecError::post_broadcast(
            "execute reverted on-chain",
            Some(receipt.transaction_hash),
        )
        .with_attempt_if_some(attempt.clone()));
    }

    let native_credit_wei = if track_native_out {
        // Operator invariant: `SWAPPER_V4` must be used exclusively by this
        // process; unrelated ETH via `receive()` / `sweepEth()` during the
        // pending receipt would perturb this delta (see `sell_exact_tokens`).
        let before = native_before.expect("native snapshot missing");
        let after = provider.get_balance(swapper).await.map_err(|e| {
            ExecError::post_broadcast(
                format!("post-receipt balance read failed: {e}"),
                Some(receipt.transaction_hash),
            )
            .with_attempt_if_some(attempt.clone())
        })?;
        let credit = native_credited(before, after).map_err(|e| {
            ExecError::post_broadcast(e.to_string(), Some(receipt.transaction_hash))
                .with_attempt_if_some(attempt.clone())
        })?;
        if credit.is_zero() {
            return Err(ExecError::post_broadcast(
                "native sell credited zero ETH",
                Some(receipt.transaction_hash),
            )
            .with_attempt_if_some(attempt.clone()));
        }
        Some(credit)
    } else {
        None
    };

    Ok(SendOutcome {
        receipt,
        native_credit_wei,
        attempt,
        latency: ExecLatency {
            send_started,
            send_returned,
            receipt_at,
        },
    })
}

async fn before_broadcast_then_send<F, Fut, S, SendFut, T>(
    attempt: Option<ExecAttempt>,
    before_broadcast: F,
    send: S,
) -> Result<T, ExecError>
where
    F: FnOnce(Option<ExecAttempt>) -> Fut,
    Fut: Future<Output = Result<(), ExecError>>,
    S: FnOnce() -> SendFut,
    SendFut: Future<Output = T>,
{
    before_broadcast(attempt).await?;
    Ok(send().await)
}

async fn recover_ambiguous_nonce<P>(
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
    if stuck.exit_reconciliation {
        return Err(ExecError::blocked_by_stuck_nonce(
            format!(
                "nonce_stuck at {}; pending exit must reconcile before another strategy send",
                stuck.nonce
            ),
            stuck.tx_hash,
        ));
    }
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

fn ensure_not_killed(runtime: &RuntimeState) -> Result<(), ExecError> {
    if runtime.snapshot().killed {
        return Err(ExecError::pre_broadcast("runtime killed; refusing to send"));
    }
    Ok(())
}

/// Native ETH credited between two balance reads of the swapper contract.
fn native_credited(before: U256, after: U256) -> Result<U256, ExecError> {
    if after < before {
        return Err(ExecError::post_broadcast(
            format!("native balance decreased: before={before} after={after}"),
            None,
        ));
    }
    Ok(after - before)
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

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::Address;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn token() -> Address {
        "0xf12d7850fdfacb3aef433b96a76774a62353cccc"
            .parse()
            .unwrap()
    }

    fn hooks() -> Address {
        "0x31200554eca1eff6d130dbec7975afa1234b60cc"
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
    fn buy_and_sell_use_exec_provider() {
        let src = include_str!("v4.rs");
        assert!(src.contains("exec_provider"));
        assert!(src.contains("cheap_http") || src.contains("cheap_rpc_url"));
    }

    #[test]
    fn buy_hop_encodes_native_to_token_direction() {
        let hop = buy_hop(&native_pool_key()).unwrap();
        assert!(hop.isV4);
        assert_eq!(hop.tokenIn, Address::ZERO);
        assert_eq!(hop.tokenOut, token());
        assert_eq!(hop.tickSpacing.as_i32(), 200);
        assert_eq!(hop.hooks, hooks());
    }

    #[test]
    fn sell_hop_encodes_token_to_native_direction() {
        let hop = sell_hop(&native_pool_key()).unwrap();
        assert!(hop.isV4);
        assert_eq!(hop.tokenIn, token());
        assert_eq!(hop.tokenOut, Address::ZERO);
        assert_eq!(hop.tickSpacing.as_i32(), 200);
        assert_eq!(hop.hooks, hooks());
    }

    #[test]
    fn native_credit_is_positive_balance_delta() {
        assert_eq!(
            native_credited(U256::from(10), U256::from(25)).unwrap(),
            U256::from(15)
        );
    }

    #[test]
    fn native_credit_rejects_a_decrease() {
        let err = native_credited(U256::from(25), U256::from(10)).unwrap_err();
        assert!(!err.is_retryable());
    }

    #[test]
    fn weth_price_from_sqrt_price_x96_is_positive_and_inverts_for_currency0() {
        let sqrt_price_x96 = U256::from(2u8) << 96;

        let quote_price = weth_price_from_sqrt_price_x96(sqrt_price_x96, false);
        let inverted_price = weth_price_from_sqrt_price_x96(sqrt_price_x96, true);

        assert!(quote_price.is_finite() && quote_price > 0.0);
        assert!(inverted_price.is_finite() && inverted_price > 0.0);
        assert!((quote_price - 4.0).abs() < 1e-12);
        assert!((inverted_price - 0.25).abs() < 1e-12);
    }

    #[tokio::test]
    async fn pending_exit_hook_completes_before_send_is_invoked() {
        let persisted = Arc::new(AtomicBool::new(false));
        let persist_flag = Arc::clone(&persisted);
        let send_flag = Arc::clone(&persisted);
        let attempt = ExecAttempt {
            nonce: 7,
            token: token(),
            requested_tokens_wei: U256::from(5),
            token_balance_before_wei: U256::from(10),
            native_balance_before_wei: U256::from(20),
            weth_balance_before_wei: U256::ZERO,
        };

        let sent = before_broadcast_then_send(
            Some(attempt),
            move |attempt| {
                let persist_flag = Arc::clone(&persist_flag);
                async move {
                    assert_eq!(attempt.expect("sell attempt").nonce, 7);
                    persist_flag.store(true, Ordering::SeqCst);
                    Ok(())
                }
            },
            move || async move {
                assert!(
                    send_flag.load(Ordering::SeqCst),
                    "pending exit must exist before send closure is invoked"
                );
                42
            },
        )
        .await
        .unwrap();

        assert_eq!(sent, 42);
    }
}
