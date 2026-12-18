use crate::config::{Config, ROBINHOOD_CHAIN_ID};
use crate::exec::{ExecAttempt, ExecError};
use crate::gas::fees_from_gwei;
use crate::nonce::NonceManager;
use crate::runtime::RuntimeState;
use crate::wallet::{broadcast_rpc_urls, should_fallback_send, HotWallet};
use alloy::consensus::TxEnvelope;
use alloy::eips::eip2718::Encodable2718;
use alloy::network::TransactionBuilder;
use alloy::primitives::{Address, B256, U256};
use alloy::providers::Provider;
use alloy::rpc::types::{TransactionReceipt, TransactionRequest};
use alloy::sol;
use alloy::transports::http::{reqwest::Client, Http};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, OwnedMutexGuard};

const WEI_PER_ETH: f64 = 1e18;
/// Fixed gas units for router swaps/approves. Skips `eth_estimateGas`.
/// Dashboard gwei is the fee cap, not this limit. 800k × 1 gwei = 0.0008 ETH cap.
const SWAP_GAS_LIMIT: u128 = 800_000;
/// WETH.withdraw is a simple burn+credit. 100k × 1 gwei = 0.0001 ETH cap.
const UNWRAP_GAS_LIMIT: u128 = 100_000;
/// Fixed gas units for a native ETH transfer.
const NATIVE_TRANSFER_GAS_LIMIT: u128 = 21_000;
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
    }

    #[sol(rpc)]
    contract IERC20 {
        function balanceOf(address account) external view returns (uint256);
        function allowance(address owner, address spender) external view returns (uint256);
        function approve(address spender, uint256 amount) external returns (bool);
    }

    #[sol(rpc)]
    contract IWETH {
        function balanceOf(address account) external view returns (uint256);
        function withdraw(uint256 wad) external;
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

#[derive(Clone, Default)]
pub struct ExecSendLock(Arc<Mutex<()>>);

impl ExecSendLock {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(())))
    }

    pub fn try_lock_owned(&self) -> Option<OwnedMutexGuard<()>> {
        Arc::clone(&self.0).try_lock_owned().ok()
    }

    pub async fn lock_owned(&self) -> OwnedMutexGuard<()> {
        Arc::clone(&self.0).lock_owned().await
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct V3Route {
    pub token: Address,
    pub fee: u32,
    pub pool: Address,
    pub weth_is_token0: bool,
}

pub struct ExecFill {
    pub tokens: f64,
    pub eth: f64,
    pub tx_hash: B256,
    pub price: f64,
    pub attempt: Option<ExecAttempt>,
}

pub async fn resolve_pool(
    cfg: &Config,
    wallet: &HotWallet,
    token: Address,
    fee: u32,
) -> Result<V3Route, ExecError> {
    let provider = wallet
        .exec_provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    let factory = IUniswapV3Factory::new(cfg.v3_factory, &provider);
    let fee_u24 = alloy::primitives::Uint::<24, 1>::from(fee);
    tracing::debug!(role = "exec", method = "getPool", "rpc");
    let pool = factory
        .getPool(token, cfg.weth, fee_u24)
        .call()
        .await
        .map_err(|e| ExecError::pre_broadcast(format!("getPool: {e}")))?
        .pool;
    if pool.is_zero() {
        return Err(ExecError::pre_broadcast("getPool returned zero"));
    }
    Ok(V3Route {
        token,
        fee,
        pool,
        weth_is_token0: weth_is_token0(cfg.weth, token),
    })
}

fn weth_is_token0(weth: Address, token: Address) -> bool {
    weth < token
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
    held: Option<OwnedMutexGuard<()>>,
) -> Result<ExecFill, ExecError> {
    let provider = wallet
        .exec_provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    let params = SwapRouter02::ExactInputSingleParams {
        tokenIn: cfg.weth,
        tokenOut: route.token,
        fee: alloy::primitives::Uint::<24, 1>::from(route.fee),
        recipient: wallet.address,
        amountIn: U256::from(eth_wei),
        amountOutMinimum: U256::from(min_tokens),
        sqrtPriceLimitX96: alloy::primitives::Uint::<160, 3>::ZERO,
    };
    let outcome = send_swap(
        &provider,
        cfg.router,
        wallet,
        nonce,
        send_lock,
        runtime,
        params,
        eth_wei,
        gas_gwei,
        false,
        None,
        held,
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
    let provider = wallet
        .exec_provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    ensure_allowance(
        &provider,
        wallet,
        nonce,
        send_lock,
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
        recipient: wallet.address,
        amountIn: U256::from(tokens_wei),
        amountOutMinimum: U256::from(min_eth),
        sqrtPriceLimitX96: alloy::primitives::Uint::<160, 3>::ZERO,
    };
    let outcome = send_swap(
        &provider,
        cfg.router,
        wallet,
        nonce,
        send_lock,
        runtime,
        params,
        0,
        gas_gwei,
        bypass_kill,
        Some(route.token),
        None,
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
    let credited = erc20_credited(&outcome.receipt, cfg.weth, wallet.address);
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
    tracing::debug!(role = "cheap", method = "slot0", "rpc");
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
    if ratio <= 0.0 {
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

/// Withdraw the full on-chain WETH balance, or skip if that would send a doomed tx.
/// `min_native` is the fee cap for `UNWRAP_GAS_LIMIT`; zero min means fees are unset.
pub(crate) fn unwrap_amount(
    weth_balance: U256,
    native_balance: U256,
    min_native: U256,
) -> Option<U256> {
    if weth_balance.is_zero() || min_native.is_zero() || native_balance < min_native {
        None
    } else {
        Some(weth_balance)
    }
}

fn unwrap_min_native(gas_gwei: f64) -> U256 {
    let fee = fees_from_gwei(gas_gwei).max_fee_per_gas;
    U256::from(UNWRAP_GAS_LIMIT).saturating_mul(U256::from(fee))
}

/// Best-effort WETH → ETH. Callers must ignore the result; a failed unwrap
/// must never fail a sell, flatten, or copy skip.
pub async fn unwrap_weth(
    cfg: &Config,
    wallet: &HotWallet,
    nonce: &NonceManager,
    send_lock: &ExecSendLock,
    runtime: &RuntimeState,
    gas_gwei: f64,
    bypass_kill: bool,
) -> Result<Option<B256>, ExecError> {
    let _guard = send_lock.0.lock().await;
    let provider = wallet
        .exec_provider()
        .map_err(|e| ExecError::pre_broadcast(format!("provider: {e}")))?;
    let weth = IWETH::new(cfg.weth, &provider);
    let weth_balance = weth
        .balanceOf(wallet.address)
        .call()
        .await
        .map_err(|e| ExecError::pre_broadcast(format!("weth balance: {e}")))?
        ._0;
    let native_balance = provider
        .get_balance(wallet.address)
        .await
        .map_err(|e| ExecError::pre_broadcast(format!("balance: {e}")))?;
    let Some(amount) = unwrap_amount(weth_balance, native_balance, unwrap_min_native(gas_gwei))
    else {
        return Ok(None);
    };
    recover_ambiguous_nonce(&provider, wallet, nonce).await?;
    if !bypass_kill {
        ensure_not_killed(runtime)?;
    }
    let reserved = nonce.reserve()?;
    let fees = fees_from_gwei(gas_gwei);
    let call = weth
        .withdraw(amount)
        .from(wallet.address)
        .nonce(reserved)
        .gas(UNWRAP_GAS_LIMIT)
        .max_fee_per_gas(fees.max_fee_per_gas)
        .max_priority_fee_per_gas(fees.max_priority_fee_per_gas);
    let broadcast = match broadcast_signed(call.into_transaction_request(), wallet, &provider).await
    {
        Ok(broadcast) => broadcast,
        Err(error) if error.is_retryable() => {
            nonce.rollback();
            return Err(error);
        }
        Err(error) => {
            if let Some(tx_hash) = error.tx_hash() {
                nonce.mark_stuck(reserved, Some(tx_hash), false);
            }
            return Err(error);
        }
    };
    let receipt = wait_receipt(&provider, broadcast.tx_hash, broadcast.receipt)
        .await
        .map_err(|error| {
            nonce.mark_stuck(reserved, Some(broadcast.tx_hash), false);
            ExecError::post_broadcast(format!("unwrap receipt: {error}"), Some(broadcast.tx_hash))
        })?;
    if !receipt.status() {
        return Err(ExecError::post_broadcast(
            "unwrap reverted",
            Some(receipt.transaction_hash),
        ));
    }
    Ok(Some(receipt.transaction_hash))
}

pub async fn transfer_native_eth(
    _cfg: &Config,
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
        Some(guard) => guard,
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
    let broadcast = match broadcast_signed(req, wallet, &provider).await {
        Ok(broadcast) => broadcast,
        Err(error) if error.is_retryable() => {
            nonce.rollback();
            return Err(error);
        }
        Err(error) => {
            if let Some(tx_hash) = error.tx_hash() {
                nonce.mark_stuck(reserved, Some(tx_hash), false);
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

pub async fn best_effort_unwrap_weth(
    cfg: &Config,
    wallet: &HotWallet,
    nonce: &NonceManager,
    send_lock: &ExecSendLock,
    runtime: &RuntimeState,
    gas_gwei: f64,
    bypass_kill: bool,
) {
    match unwrap_weth(
        cfg,
        wallet,
        nonce,
        send_lock,
        runtime,
        gas_gwei,
        bypass_kill,
    )
    .await
    {
        Ok(Some(tx_hash)) => {
            tracing::info!(%tx_hash, wallet = %wallet.address, "unwrapped WETH to ETH");
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(
                wallet = %wallet.address,
                ?error,
                "WETH unwrap failed; sells already committed, next copy will retry"
            );
        }
    }
}

pub async fn best_effort_unwrap_pool(
    cfg: &Config,
    pool: &crate::wallet::WalletPool,
    runtime: &RuntimeState,
    gas_gwei: f64,
    bypass_kill: bool,
) {
    for slot in &pool.slots {
        if !slot.enabled.load(std::sync::atomic::Ordering::Relaxed) {
            continue;
        }
        best_effort_unwrap_weth(
            cfg,
            &slot.wallet,
            slot.nonce.as_ref(),
            &slot.send_lock,
            runtime,
            gas_gwei,
            bypass_kill,
        )
        .await;
    }
}

async fn ensure_allowance<P>(
    provider: &P,
    wallet: &HotWallet,
    nonce: &NonceManager,
    _send_lock: &ExecSendLock,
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
        .gas(SWAP_GAS_LIMIT)
        .max_fee_per_gas(fees.max_fee_per_gas)
        .max_priority_fee_per_gas(fees.max_priority_fee_per_gas);
    let broadcast = match broadcast_signed(call.into_transaction_request(), wallet, provider).await
    {
        Ok(broadcast) => broadcast,
        Err(error) if error.is_retryable() => {
            nonce.rollback();
            return Err(error);
        }
        Err(error) => {
            if let Some(tx_hash) = error.tx_hash() {
                nonce.mark_stuck(reserved, Some(tx_hash), false);
            }
            return Err(error);
        }
    };
    let receipt = wait_receipt(provider, broadcast.tx_hash, broadcast.receipt)
        .await
        .map_err(|error| {
            nonce.mark_stuck(reserved, Some(broadcast.tx_hash), false);
            ExecError::post_broadcast(format!("approve receipt: {error}"), Some(broadcast.tx_hash))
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
    router: Address,
    wallet: &HotWallet,
    nonce: &NonceManager,
    send_lock: &ExecSendLock,
    runtime: &RuntimeState,
    mut params: SwapRouter02::ExactInputSingleParams,
    value_wei: u128,
    gas_gwei: f64,
    bypass_kill: bool,
    reconcile_token: Option<Address>,
    held: Option<OwnedMutexGuard<()>>,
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
    let _guard = match held {
        Some(guard) => guard,
        None => send_lock.lock_owned().await,
    };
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
    });
    if !bypass_kill {
        if let Err(error) = ensure_not_killed(runtime) {
            nonce.rollback();
            return Err(error);
        }
    }
    let fees = fees_from_gwei(gas_gwei);
    let router = SwapRouter02::new(router, provider);
    let mut call = router
        .exactInputSingle(params)
        .from(wallet.address)
        .nonce(reserved)
        .gas(SWAP_GAS_LIMIT)
        .max_fee_per_gas(fees.max_fee_per_gas)
        .max_priority_fee_per_gas(fees.max_priority_fee_per_gas);
    if value_wei > 0 {
        call = call.value(U256::from(value_wei));
    }
    before_broadcast(attempt.clone()).await.map_err(|e| {
        nonce.rollback();
        e
    })?;
    let broadcast = match broadcast_signed(call.into_transaction_request(), wallet, provider).await
    {
        Ok(broadcast) => broadcast,
        Err(error) if error.is_retryable() => {
            nonce.rollback();
            return Err(error);
        }
        Err(error) => {
            return Err(error.with_attempt_if_some(attempt.clone()));
        }
    };
    let tx_hash = broadcast.tx_hash;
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
    let receipt = match wait_receipt(provider, tx_hash, broadcast.receipt).await {
        Ok(receipt) => receipt,
        Err(error) => {
            nonce.mark_stuck(reserved, Some(tx_hash), reconcile_token.is_some());
            return Err(ExecError::post_broadcast(
                format!("receipt poll failed: {error}"),
                Some(tx_hash),
            )
            .with_attempt_if_some(attempt.clone()));
        }
    };
    if !receipt.status() {
        return Err(ExecError::post_broadcast(
            "exactInputSingle reverted on-chain",
            Some(receipt.transaction_hash),
        )
        .with_attempt_if_some(attempt.clone()));
    }
    Ok(SendOutcome { receipt, attempt })
}

struct SignedBroadcast {
    tx_hash: B256,
    receipt: Option<TransactionReceipt>,
}

const SEND_SYNC_TIMEOUT: Duration = Duration::from_secs(2);
const RECEIPT_POLL: Duration = Duration::from_millis(100);
const RECEIPT_TIMEOUT: Duration = Duration::from_secs(60);

async fn broadcast_signed<P>(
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
    let send = wallet
        .send_provider()
        .map_err(|e| ExecError::pre_broadcast(format!("send provider: {e}")))?;
    let urls = broadcast_rpc_urls(wallet.exec_rpc_url(), wallet.send_rpc_url());
    let sequencer = wallet.send_rpc_url();
    let distinct = urls.len() > 1;

    let mut last_err = None;
    for (index, url) in urls.iter().enumerate() {
        if distinct && *url == sequencer {
            match tokio::time::timeout(
                SEND_SYNC_TIMEOUT,
                send.client().request::<_, TransactionReceipt>(
                    "eth_sendRawTransactionSync",
                    (format!("0x{}", hex::encode(&encoded)),),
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
                    tracing::debug!(role = "send", method = "eth_sendRawTransactionSync", %tx_hash, error = %e, "eth_sendRawTransactionSync failed");
                }
                Err(_) => {
                    tracing::debug!(role = "send", method = "eth_sendRawTransactionSync", %tx_hash, "eth_sendRawTransactionSync timed out");
                }
            }
        }

        let sent = if *url == sequencer {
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
                    tracing::info!(role = "send", method = "eth_sendRawTransaction", %tx_hash, error = %msg, "send RPC already has tx; polling receipt");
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
                        "alchemy send failed; falling back to sequencer"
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

async fn wait_receipt<P>(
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
    tracing::debug!(role = "exec", method = "eth_getTransactionCount", "rpc");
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
    fn weth_token1_inverts_slot0_ratio() {
        // sqrtPriceX96 = 2^96 → ratio 1. If WETH is token1, eth_per_token = 1.
        let one = alloy::primitives::Uint::<160, 3>::from(1u128 << 96);
        let p = price_from_sqrt(one, false);
        assert!((p - 1.0).abs() < 1e-9);
    }

    #[test]
    fn weth_token0_reports_eth_per_token_not_tokens_per_eth() {
        // sqrtPriceX96 = 2 * 2^96 → token1/token0 = 4.
        // WETH is token0 ⇒ mark must be ETH per token = 1/4, matching fill.eth/fill.tokens.
        let two = alloy::primitives::Uint::<160, 3>::from(2u128 << 96);
        let p = price_from_sqrt(two, true);
        assert!(
            (p - 0.25).abs() < 1e-9,
            "expected ETH/token 0.25, got {p} (inverted mark fires TP at T+0)"
        );
    }

    #[test]
    fn swap_gas_limit_skips_estimate_gas() {
        assert_eq!(SWAP_GAS_LIMIT, 800_000);
    }

    #[test]
    fn weth_is_token0_follows_uniswap_address_sort() {
        let weth = addr("0x0bd7d308f8e1639fab988df18a8011f41eacad73");
        let higher = addr("0xe3d8b13f7ba8d8e214ab5e066f72d1cd469b861b");
        let lower = addr("0x0a00000000000000000000000000000000000000");
        assert!(weth_is_token0(weth, higher));
        assert!(!weth_is_token0(weth, lower));
    }

    fn addr(value: &str) -> Address {
        value.parse().unwrap()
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
        assert_eq!(
            clamp_sell_wei(U256::from(u128::MAX), U256::from(80u64)),
            Some(U256::from(80u64))
        );
    }

    #[test]
    fn unwrap_gas_limit_is_small_enough_for_dust_native() {
        assert_eq!(UNWRAP_GAS_LIMIT, 100_000);
        assert!(UNWRAP_GAS_LIMIT < SWAP_GAS_LIMIT);
    }

    #[test]
    fn unwrap_skips_when_weth_is_zero() {
        assert_eq!(
            unwrap_amount(
                U256::ZERO,
                U256::from(1_000_000_000_000_000u128),
                U256::from(1u64)
            ),
            None
        );
    }

    #[test]
    fn unwrap_skips_when_native_cannot_pay_gas() {
        let weth = U256::from(26_005_950_000_000_000u128);
        assert_eq!(unwrap_amount(weth, U256::ZERO, U256::from(1u64)), None);
        assert_eq!(
            unwrap_amount(weth, U256::from(99u64), U256::from(100u64)),
            None
        );
        assert_eq!(
            unwrap_amount(weth, U256::from(1_000_000_000_000_000u128), U256::ZERO),
            None
        );
    }

    #[test]
    fn unwrap_withdraws_full_onchain_weth_balance() {
        let weth = U256::from(26_005_950_000_000_000u128);
        let native = U256::from(2_776_520_000_000_000u128);
        assert_eq!(unwrap_amount(weth, native, U256::from(1u64)), Some(weth));
    }
}
