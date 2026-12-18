use crate::config::Config;
use crate::exec::{ExecAttempt, ExecError, ExecFill, ExecLockGuard, ExecSendLock};
use crate::gas::fees_from_gwei;
use crate::nonce::NonceManager;
use crate::runtime::RuntimeState;
use crate::wallet::HotWallet;
use alloy::primitives::{Address, Bytes, B256, U256};
use alloy::providers::Provider;
use alloy::rpc::types::TransactionReceipt;
use alloy::sol;
use alloy::sol_types::SolCall;
use alloy::transports::http::{reqwest::Client, Http};
use serde::{Deserialize, Serialize};
use std::future::Future;
const WEI_PER_ETH: f64 = 1e18;
const NOTHING_TO_SELL: &str = "nothing to sell: token balance is zero";
const TRANSFER_TOPIC0: B256 =
    alloy::primitives::b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");

sol! {
    #[sol(rpc)]
    contract SwapRouter02 {
        struct ExactInputSingleParams {
            address tokenIn;
            address tokenOut;
            uint24 fee;
            address recipient;
            uint256 amountIn;
            uint256 amountOutMinimum;
            uint160 sqrtPriceLimitX96;
        }

        function exactInputSingle(ExactInputSingleParams params) external payable returns (uint256 amountOut);
        function unwrapWETH9(uint256 amountMinimum, address recipient) external payable;
        function multicall(bytes[] data) external payable returns (bytes[] memory results);
    }

    #[sol(rpc)]
    contract IERC20 {
        function balanceOf(address account) external view returns (uint256);
        function allowance(address owner, address spender) external view returns (uint256);
        function approve(address spender, uint256 amount) external returns (bool);
    }

    #[sol(rpc)]
    contract IUniswapV3Factory {
        function getPool(address tokenA, address tokenB, uint24 fee) external view returns (address pool);
    }

    #[sol(rpc)]
    contract IUniswapV3Pool {
        function token0() external view returns (address);
        function slot0() external view returns (uint160 sqrtPriceX96, int24 tick, uint16 observationIndex, uint16 observationCardinality, uint16 observationCardinalityNext, uint8 feeProtocol, bool unlocked);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct V3Route {
    pub token: Address,
    pub fee: u32,
    pub pool: Address,
    pub weth_is_token0: bool,
}

pub async fn resolve_pool(
    cfg: &Config,
    wallet: &HotWallet,
    token: Address,
    fee: u32,
) -> Result<V3Route, ExecError> {
    let provider = wallet
        .provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    let factory = IUniswapV3Factory::new(cfg.v3_factory, &provider);
    let fee_u24 = alloy::primitives::Uint::<24, 1>::from(fee);
    let pool = factory
        .getPool(token, cfg.weth, fee_u24)
        .call()
        .await
        .map_err(|e| ExecError::pre_broadcast(format!("getPool: {e}")))?
        .pool;
    if pool.is_zero() {
        return Err(ExecError::pre_broadcast("getPool returned zero"));
    }
    let token0 = IUniswapV3Pool::new(pool, &provider)
        .token0()
        .call()
        .await
        .map_err(|e| ExecError::pre_broadcast(format!("token0: {e}")))?
        ._0;
    Ok(V3Route {
        token,
        fee,
        pool,
        weth_is_token0: token0 == cfg.weth,
    })
}

pub async fn buy_exact_eth(
    cfg: &Config,
    wallet: &HotWallet,
    nonce: &NonceManager,
    send_lock: &ExecSendLock,
    runtime: &RuntimeState,
    route: &V3Route,
    eth_wei: u128,
    min_tokens: u128,
    gas_gwei: f64,
) -> Result<ExecFill, ExecError> {
    let reserved = send_lock.lock_owned().await;
    buy_exact_eth_reserved(
        cfg, wallet, nonce, runtime, route, eth_wei, min_tokens, gas_gwei, reserved,
    )
    .await
}

pub async fn buy_exact_eth_reserved(
    cfg: &Config,
    wallet: &HotWallet,
    nonce: &NonceManager,
    runtime: &RuntimeState,
    route: &V3Route,
    eth_wei: u128,
    min_tokens: u128,
    gas_gwei: f64,
    _reserved: ExecLockGuard,
) -> Result<ExecFill, ExecError> {
    let provider = wallet
        .provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    let params = SwapRouter02::ExactInputSingleParams {
        tokenIn: cfg.weth,
        tokenOut: route.token,
        fee: alloy::primitives::Uint::<24, 1>::from(route.fee),
        recipient: wallet.address,
        amountIn: U256::from(eth_wei),
        amountOutMinimum: U256::from(min_tokens.max(1)),
        sqrtPriceLimitX96: alloy::primitives::Uint::<160, 3>::ZERO,
    };
    let outcome = send_swap(
        &provider,
        cfg,
        wallet,
        nonce,
        runtime,
        params,
        eth_wei,
        gas_gwei,
        false,
        None,
        false,
        |_| async { Ok(()) },
        |_| async { Ok(()) },
    )
    .await?;
    let tx_hash = outcome.receipt.transaction_hash;
    let credited = erc20_credited(&outcome.receipt, route.token, wallet.address);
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

pub async fn sell_exact_tokens<F, Fut, H, HFut>(
    cfg: &Config,
    wallet: &HotWallet,
    nonce: &NonceManager,
    send_lock: &ExecSendLock,
    runtime: &RuntimeState,
    route: &V3Route,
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
    let _guard = send_lock.lock_owned().await;
    let provider = wallet
        .provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    ensure_allowance(
        &provider,
        wallet,
        nonce,
        runtime,
        cfg,
        route.token,
        gas_gwei,
        bypass_kill,
    )
    .await?;
    let params = SwapRouter02::ExactInputSingleParams {
        tokenIn: route.token,
        tokenOut: cfg.weth,
        fee: alloy::primitives::Uint::<24, 1>::from(route.fee),
        recipient: cfg.router,
        amountIn: U256::from(tokens_wei),
        amountOutMinimum: U256::from(min_eth.max(1)),
        sqrtPriceLimitX96: alloy::primitives::Uint::<160, 3>::ZERO,
    };
    let outcome = send_swap(
        &provider,
        cfg,
        wallet,
        nonce,
        runtime,
        params,
        0,
        gas_gwei,
        bypass_kill,
        Some(route.token),
        true,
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
    let credited = erc20_credited(&outcome.receipt, cfg.weth, cfg.router).max(erc20_credited(
        &outcome.receipt,
        cfg.weth,
        wallet.address,
    ));
    if credited == 0 {
        return Err(
            ExecError::post_broadcast("sell credited zero WETH", Some(tx_hash))
                .with_attempt(outcome.attempt.expect("sell attempt snapshot missing")),
        );
    }
    let sold_wei = outcome
        .attempt
        .as_ref()
        .and_then(|attempt| u128::try_from(attempt.requested_tokens_wei).ok())
        .unwrap_or(tokens_wei);
    let tokens = wei_to_eth(sold_wei);
    let eth = wei_to_eth(credited);
    Ok(ExecFill {
        tokens,
        eth,
        tx_hash,
        price: if tokens > 0.0 { eth / tokens } else { 0.0 },
        attempt: outcome.attempt,
    })
}

pub async fn read_mark_price(wallet: &HotWallet, route: &V3Route) -> Result<f64, ExecError> {
    let provider = wallet
        .provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    let slot0 = IUniswapV3Pool::new(route.pool, &provider)
        .slot0()
        .call()
        .await
        .map_err(|e| ExecError::pre_broadcast(format!("slot0: {e}")))?;
    Ok(price_from_sqrt(slot0.sqrtPriceX96, route.weth_is_token0))
}

fn price_from_sqrt(sqrt_price_x96: alloy::primitives::Uint<160, 3>, weth_is_token0: bool) -> f64 {
    let sqrt = sqrt_price_x96.to_string().parse::<f64>().unwrap_or(0.0);
    let q96 = 2f64.powi(96);
    let ratio = (sqrt / q96).powi(2);
    if ratio <= 0.0 || !ratio.is_finite() {
        return 0.0;
    }
    if weth_is_token0 {
        1.0 / ratio
    } else {
        ratio
    }
}

pub(crate) fn clamp_sell_wei(intended_wei: U256, balance_wei: U256) -> Option<U256> {
    let amount = intended_wei.min(balance_wei);
    if amount.is_zero() {
        None
    } else {
        Some(amount)
    }
}

pub(crate) fn min_out_wei(notional_eth: f64, fraction: f64) -> u128 {
    if !notional_eth.is_finite() || notional_eth <= 0.0 || !fraction.is_finite() || fraction <= 0.0
    {
        return 1;
    }
    let wei = (notional_eth * fraction * WEI_PER_ETH).round();
    if wei < 1.0 {
        1
    } else {
        wei as u128
    }
}

pub(crate) fn proceeds_look_confirmed(
    token_before: U256,
    token_after: U256,
    native_before: U256,
    native_after: U256,
    weth_before: U256,
    weth_after: U256,
) -> bool {
    token_after < token_before && (native_after > native_before || weth_after > weth_before)
}

async fn ensure_allowance<P>(
    provider: &P,
    wallet: &HotWallet,
    nonce: &NonceManager,
    runtime: &RuntimeState,
    cfg: &Config,
    token: Address,
    gas_gwei: f64,
    bypass_kill: bool,
) -> Result<(), ExecError>
where
    P: Provider<Http<Client>> + Clone,
{
    let erc20 = IERC20::new(token, provider);
    let allowance = erc20
        .allowance(wallet.address, cfg.router)
        .call()
        .await
        .map_err(|e| ExecError::pre_broadcast(format!("allowance: {e}")))?
        ._0;
    if allowance > U256::from(u128::MAX / 2) {
        return Ok(());
    }
    recover_ambiguous_nonce(provider, wallet, nonce).await?;
    if !bypass_kill {
        ensure_not_killed(runtime)?;
    }
    let reserved = nonce.reserve()?;
    let fees = fees_from_gwei(gas_gwei);
    let call = erc20
        .approve(cfg.router, U256::MAX)
        .from(wallet.address)
        .nonce(reserved)
        .max_fee_per_gas(fees.max_fee_per_gas)
        .max_priority_fee_per_gas(fees.max_priority_fee_per_gas);
    let pending = call.send().await.map_err(|e| {
        nonce.rollback();
        ExecError::pre_broadcast(format!("approve send rejected: {e}"))
    })?;
    let tx_hash = *pending.tx_hash();
    let receipt = pending.get_receipt().await.map_err(|e| {
        nonce.mark_stuck(reserved, Some(tx_hash), false);
        ExecError::post_broadcast(format!("approve receipt: {e}"), Some(tx_hash))
    })?;
    if !receipt.status() {
        return Err(ExecError::post_broadcast(
            "approve reverted",
            Some(receipt.transaction_hash),
        ));
    }
    Ok(())
}

struct SendOutcome {
    receipt: TransactionReceipt,
    attempt: Option<ExecAttempt>,
}

async fn send_swap<P, F, Fut, H, HFut>(
    provider: &P,
    cfg: &Config,
    wallet: &HotWallet,
    nonce: &NonceManager,
    runtime: &RuntimeState,
    mut params: SwapRouter02::ExactInputSingleParams,
    value_wei: u128,
    gas_gwei: f64,
    bypass_kill: bool,
    reconcile_token: Option<Address>,
    unwrap_weth: bool,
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
    let native_before = provider
        .get_balance(wallet.address)
        .await
        .map_err(|e| ExecError::pre_broadcast(format!("balance: {e}")))?;
    let token_balance_before = if let Some(token) = reconcile_token {
        Some(
            IERC20::new(token, provider)
                .balanceOf(wallet.address)
                .call()
                .await
                .map_err(|e| ExecError::pre_broadcast(format!("token balance: {e}")))?
                ._0,
        )
    } else {
        None
    };
    let weth_before = if reconcile_token.is_some() {
        IERC20::new(cfg.weth, provider)
            .balanceOf(wallet.address)
            .call()
            .await
            .map_err(|e| ExecError::pre_broadcast(format!("weth balance: {e}")))?
            ._0
    } else {
        U256::ZERO
    };
    if let Some(balance) = token_balance_before {
        match clamp_sell_wei(params.amountIn, balance) {
            None => return Err(ExecError::pre_broadcast(NOTHING_TO_SELL)),
            Some(amount) => params.amountIn = amount,
        }
    }
    let reserved = nonce.reserve()?;
    let attempt = reconcile_token.map(|token| ExecAttempt {
        nonce: reserved,
        token,
        requested_tokens_wei: params.amountIn,
        token_balance_before_wei: token_balance_before.expect("sell token snapshot missing"),
        native_balance_before_wei: native_before,
        weth_balance_before_wei: weth_before,
    });
    if !bypass_kill {
        if let Err(error) = ensure_not_killed(runtime) {
            nonce.rollback();
            return Err(error);
        }
    }
    let fees = fees_from_gwei(gas_gwei);
    let router = SwapRouter02::new(cfg.router, provider);
    before_broadcast(attempt.clone()).await.map_err(|e| {
        nonce.rollback();
        e
    })?;
    let swap_data = Bytes::from(
        SwapRouter02::exactInputSingleCall {
            params: params.clone(),
        }
        .abi_encode(),
    );
    let mut calls = vec![swap_data];
    if unwrap_weth {
        calls.push(Bytes::from(
            SwapRouter02::unwrapWETH9Call {
                amountMinimum: params.amountOutMinimum,
                recipient: wallet.address,
            }
            .abi_encode(),
        ));
    }
    let mut call = router
        .multicall(calls)
        .from(wallet.address)
        .nonce(reserved)
        .max_fee_per_gas(fees.max_fee_per_gas)
        .max_priority_fee_per_gas(fees.max_priority_fee_per_gas);
    if value_wei > 0 {
        call = call.value(U256::from(value_wei));
    }
    let pending = match call.send().await {
        Ok(pending) => pending,
        Err(error) => {
            nonce.rollback();
            return Err(ExecError::pre_broadcast(format!(
                "broadcast rejected: {error}"
            )));
        }
    };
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
    let receipt = pending.get_receipt().await.map_err(|error| {
        nonce.mark_stuck(reserved, Some(tx_hash), reconcile_token.is_some());
        ExecError::post_broadcast(format!("receipt poll failed: {error}"), Some(tx_hash))
            .with_attempt_if_some(attempt.clone())
    })?;
    if !receipt.status() {
        return Err(ExecError::post_broadcast(
            "router swap reverted on-chain",
            Some(receipt.transaction_hash),
        )
        .with_attempt_if_some(attempt.clone()));
    }
    Ok(SendOutcome { receipt, attempt })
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
                    "nonce_stuck at {}; pending-count failed: {error}",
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
                "nonce_stuck at {}; no hash and chain pending has not advanced",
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
                format!("nonce_stuck receipt failed: {error}"),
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
                format!("nonce_stuck tx lookup failed: {error}"),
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

fn erc20_credited(receipt: &TransactionReceipt, token: Address, recipient: Address) -> u128 {
    receipt.inner.logs().iter().fold(0u128, |sum, log| {
        let topics = log.topics();
        if log.inner.address != token || topics.len() < 3 || topics[0] != TRANSFER_TOPIC0 {
            return sum;
        }
        if Address::from_word(topics[2]) != recipient {
            return sum;
        }
        let data = log.data().data.as_ref();
        if data.len() < 32 {
            return sum;
        }
        sum.saturating_add(u128::try_from(U256::from_be_slice(&data[..32])).unwrap_or(u128::MAX))
    })
}

fn wei_to_eth(wei: u128) -> f64 {
    wei as f64 / WEI_PER_ETH
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot0_ratio_one_is_one_eth_per_token_either_order() {
        let one = alloy::primitives::Uint::<160, 3>::from(1u128 << 96);
        assert!((price_from_sqrt(one, true) - 1.0).abs() < 1e-9);
        assert!((price_from_sqrt(one, false) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn weth_token0_inverts_slot0_ratio_to_eth_per_token() {
        // sqrtPriceX96 = 2 * 2^96 → P = token1/token0 = 4.
        let sqrt = alloy::primitives::Uint::<160, 3>::from(1u128 << 97);
        let weth_token0 = price_from_sqrt(sqrt, true);
        let weth_token1 = price_from_sqrt(sqrt, false);
        assert!(
            (weth_token0 - 0.25).abs() < 1e-9,
            "WETH token0 must invert P=4 to 0.25 ETH/token, got {weth_token0}"
        );
        assert!(
            (weth_token1 - 4.0).abs() < 1e-9,
            "WETH token1 keeps P=4 ETH/token, got {weth_token1}"
        );
        assert!((weth_token0 * weth_token1 - 1.0).abs() < 1e-9);
    }

    #[test]
    fn min_out_is_half_of_spot_notional() {
        assert_eq!(min_out_wei(0.01, 0.5), 5_000_000_000_000_000);
        assert_eq!(min_out_wei(0.0, 0.5), 1);
    }

    #[test]
    fn clamp_sell_never_overshoots_onchain_balance() {
        assert_eq!(
            clamp_sell_wei(U256::from(100u64), U256::from(80u64)),
            Some(U256::from(80u64))
        );
        assert_eq!(
            clamp_sell_wei(U256::from(50u64), U256::from(80u64)),
            Some(U256::from(50u64))
        );
        assert_eq!(clamp_sell_wei(U256::from(3638u64), U256::ZERO), None);
    }

    #[test]
    fn proceeds_confirmed_if_tokens_dropped_and_weth_rose() {
        assert!(proceeds_look_confirmed(
            U256::from(10u64),
            U256::from(3u64),
            U256::from(100u64),
            U256::from(99u64),
            U256::from(0u64),
            U256::from(50u64),
        ));
        assert!(!proceeds_look_confirmed(
            U256::from(10u64),
            U256::from(3u64),
            U256::from(100u64),
            U256::from(99u64),
            U256::from(0u64),
            U256::from(0u64),
        ));
        assert!(proceeds_look_confirmed(
            U256::from(10u64),
            U256::from(3u64),
            U256::from(100u64),
            U256::from(150u64),
            U256::from(0u64),
            U256::from(0u64),
        ));
    }
}
