//! Float-transfer planning + on-chain execute for Hot / V2 / V3 / V4 custody buckets.
//!
//! Planning is pure (no RPC). [`execute`] signs via the shared [`HotWallet`] +
//! [`NonceManager`] and returns completed tx hashes even on mid-sequence failure.

use crate::config::Config;
use crate::control::ControlState;
use crate::execution::executor::NonceManager;
use crate::execution::wallet::{
    read_eth_weth_balance, HotWallet, RadarSwapper, RadarSwapperV2, RadarSwapperV4,
};
use alloy::contract::SolCallBuilder;
use alloy::network::TransactionBuilder;
use alloy::primitives::{Address, U256};
use alloy::providers::Provider;
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::SolCall;
use alloy::transports::http::{reqwest::Client, Http};
use std::time::Duration;

sol! {
    #[sol(rpc)]
    interface IWETH {
        function withdraw(uint256 wad) external;
    }
}

/// Fixed ETH reserved on the hot wallet when it is the transfer source.
pub const HOT_GAS_FLOOR_ETH: f64 = 0.005;

/// One of the float custody buckets operators can move between.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FloatBucket {
    Hot,
    V2,
    V3,
    V4,
}

impl FloatBucket {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hot => "hot",
            Self::V2 => "v2",
            Self::V3 => "v3",
            Self::V4 => "v4",
        }
    }
}

impl std::str::FromStr for FloatBucket {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "hot" => Ok(Self::Hot),
            "v2" => Ok(Self::V2),
            "v3" => Ok(Self::V3),
            "v4" => Ok(Self::V4),
            _ => Err(()),
        }
    }
}

/// Snapshot of balances used by [`plan`] / [`spendable`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Balances {
    pub hot_eth: f64,
    pub v2_weth: f64,
    pub v3_weth: f64,
    pub v4_eth: f64,
}

/// Read live Hot/V2/V3/V4 balances for planning — concurrent RPC reads, same
/// shape `server::wallet_transfer` builds inline. Shared so
/// [`crate::execution::rebalance`] doesn't duplicate the balance-gathering
/// logic. A configured-but-unreadable venue is a hard error (callers can't
/// safely plan a move without knowing every bucket's real level); an
/// unconfigured venue (empty address) reads as `0.0`, same as the manual
/// transfer endpoint.
pub async fn read_balances(cfg: &Config, hw: &HotWallet) -> Result<Balances, String> {
    let weth: Address = crate::detector::WETH
        .parse()
        .map_err(|_| "WETH address const is invalid".to_string())?;

    let v2 = parse_opt_addr(&cfg.swapper_v2_address);
    let v3 = parse_opt_addr(&cfg.swapper_address);
    let v4 = parse_opt_addr(&cfg.swapper_v4_address);

    let hot_fut = read_eth_weth_balance(&hw.rpc_url, weth, hw.address);
    let v2_fut = async {
        match v2 {
            Some(addr) => Some(read_eth_weth_balance(&hw.rpc_url, weth, addr).await),
            None => None,
        }
    };
    let v3_fut = async {
        match v3 {
            Some(addr) => Some(read_eth_weth_balance(&hw.rpc_url, weth, addr).await),
            None => None,
        }
    };
    let v4_fut = async {
        match v4 {
            Some(addr) => Some(read_eth_weth_balance(&hw.rpc_url, weth, addr).await),
            None => None,
        }
    };
    let (hot_res, v2_res, v3_res, v4_res) = tokio::join!(hot_fut, v2_fut, v3_fut, v4_fut);

    let hot_eth = hot_res
        .map_err(|e| format!("failed to read hot balance: {e}"))?
        .0;
    let v2_weth = match v2_res {
        None => 0.0,
        Some(Ok((_, w))) => w,
        Some(Err(e)) => return Err(format!("failed to read V2 balance: {e}")),
    };
    let v3_weth = match v3_res {
        None => 0.0,
        Some(Ok((_, w))) => w,
        Some(Err(e)) => return Err(format!("failed to read V3 balance: {e}")),
    };
    let v4_eth = match v4_res {
        None => 0.0,
        Some(Ok((eth, _))) => eth,
        Some(Err(e)) => return Err(format!("failed to read V4 balance: {e}")),
    };

    Ok(Balances {
        hot_eth,
        v2_weth,
        v3_weth,
        v4_eth,
    })
}

/// Validated transfer ready for [`execute`].
#[derive(Debug, Clone, PartialEq)]
pub struct TransferPlan {
    pub from: FloatBucket,
    pub to: FloatBucket,
    pub amount_eth: f64,
    pub preview: &'static str,
}

/// Why a preview or plan was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferPlanError {
    SameBucket,
    InvalidPair,
    AmountNonPositive,
    ExceedsSpendable,
    BelowGasFloor,
}

impl TransferPlanError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SameBucket => "from and to must differ",
            Self::InvalidPair => "pair is not allowlisted",
            Self::AmountNonPositive => "amount_eth must be > 0",
            Self::ExceedsSpendable => "amount exceeds spendable balance",
            Self::BelowGasFloor => "hot wallet needs ≥ 0.005 ETH for multi-step gas",
        }
    }
}

/// Pairs that run more than one on-chain step and therefore need hot ETH for
/// intermediate gas (wrap / unwrap / second hop), not just the source float.
fn needs_hot_gas_floor(from: FloatBucket, to: FloatBucket) -> bool {
    matches!(
        (from, to),
        (FloatBucket::Hot, FloatBucket::V2)
            | (FloatBucket::Hot, FloatBucket::V3)
            | (FloatBucket::V3, FloatBucket::V4)
            | (FloatBucket::V4, FloatBucket::V3)
    )
}

/// Bound receipt waits roughly to the executor stuck window: `stuck_blocks`
/// at ~2s/block (Base), with a floor so tiny configs still time out.
fn receipt_timeout(cfg: &Config) -> Duration {
    Duration::from_secs(cfg.stuck_blocks.saturating_mul(2).max(30))
}

/// Successful float move (one or more on-chain steps).
#[derive(Debug, Clone, PartialEq)]
pub struct TransferResult {
    pub from: FloatBucket,
    pub to: FloatBucket,
    pub amount_eth: f64,
    pub preview: String,
    pub txs: Vec<String>,
}

/// On-chain / mid-sequence failure. Completed step hashes live in [`txs`] so
/// ops can recover without guessing what already landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainFailure {
    pub message: String,
    pub txs: Vec<String>,
}

impl From<&str> for ChainFailure {
    fn from(message: &str) -> Self {
        Self {
            message: message.to_string(),
            txs: Vec::new(),
        }
    }
}

impl From<String> for ChainFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            txs: Vec::new(),
        }
    }
}

/// Execute / HTTP refusal reasons. [`status`] maps to HTTP codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferExecError {
    Killed,
    NoWallet,
    Plan(TransferPlanError),
    /// Missing/invalid swapper address or other config needed for the pair.
    Config(String),
    Chain(ChainFailure),
}

impl TransferExecError {
    pub fn status(&self) -> u16 {
        match self {
            Self::Killed | Self::NoWallet => 409,
            Self::Plan(_) | Self::Config(_) => 400,
            Self::Chain(_) => 502,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Killed => "kill switch is engaged".into(),
            Self::NoWallet => "no live wallet".into(),
            Self::Plan(e) => e.as_str().into(),
            Self::Config(m) => m.clone(),
            Self::Chain(c) => c.message.clone(),
        }
    }

    /// Completed tx hashes when a multi-step move failed mid-sequence.
    pub fn txs(&self) -> &[String] {
        match self {
            Self::Chain(c) => &c.txs,
            _ => &[],
        }
    }

    fn chain(message: impl Into<String>, txs: Vec<String>) -> Self {
        Self::Chain(ChainFailure {
            message: message.into(),
            txs,
        })
    }
}

/// Human-readable step summary for an allowlisted pair.
pub fn preview(from: FloatBucket, to: FloatBucket) -> Result<&'static str, TransferPlanError> {
    if from == to {
        return Err(TransferPlanError::SameBucket);
    }
    match (from, to) {
        (FloatBucket::Hot, FloatBucket::V2) => Ok("Hot → V2: send ETH, then wrap"),
        (FloatBucket::Hot, FloatBucket::V3) => Ok("Hot → V3: send ETH, then wrap"),
        (FloatBucket::Hot, FloatBucket::V4) => Ok("Hot → V4: send ETH"),
        (FloatBucket::V2, FloatBucket::Hot) => Ok("V2 → Hot: sweep WETH"),
        (FloatBucket::V3, FloatBucket::Hot) => Ok("V3 → Hot: sweep WETH"),
        (FloatBucket::V4, FloatBucket::Hot) => Ok("V4 → Hot: sweep ETH"),
        (FloatBucket::V3, FloatBucket::V4) => Ok("V3 → V4: sweep WETH, unwrap on hot, send ETH"),
        (FloatBucket::V4, FloatBucket::V3) => Ok("V4 → V3: sweep ETH, send to V3, wrap"),
        _ => Err(TransferPlanError::InvalidPair),
    }
}

/// Max ETH the operator may move from `from`, given current balances.
///
/// Hot subtracts [`HOT_GAS_FLOOR_ETH`]; V2/V3/V4 use their full float.
pub fn spendable(from: FloatBucket, hot_eth: f64, v2_weth: f64, v3_weth: f64, v4_eth: f64) -> f64 {
    match from {
        FloatBucket::Hot => (hot_eth - HOT_GAS_FLOOR_ETH).max(0.0),
        FloatBucket::V2 => v2_weth.max(0.0),
        FloatBucket::V3 => v3_weth.max(0.0),
        FloatBucket::V4 => v4_eth.max(0.0),
    }
}

/// Validate pair + amount against balances; return a plan with preview text.
pub fn plan(
    from: FloatBucket,
    to: FloatBucket,
    amount_eth: f64,
    balances: &Balances,
) -> Result<TransferPlan, TransferPlanError> {
    let preview_text = preview(from, to)?;
    if amount_eth <= 0.0 {
        return Err(TransferPlanError::AmountNonPositive);
    }
    let cap = spendable(
        from,
        balances.hot_eth,
        balances.v2_weth,
        balances.v3_weth,
        balances.v4_eth,
    );
    if amount_eth > cap {
        return Err(TransferPlanError::ExceedsSpendable);
    }
    if needs_hot_gas_floor(from, to) && balances.hot_eth < HOT_GAS_FLOOR_ETH {
        return Err(TransferPlanError::BelowGasFloor);
    }
    Ok(TransferPlan {
        from,
        to,
        amount_eth,
        preview: preview_text,
    })
}

fn parse_opt_addr(raw: &str) -> Option<Address> {
    let t = raw.trim();
    if t.is_empty() {
        None
    } else {
        t.parse().ok()
    }
}

fn require_addr(raw: &str, label: &str) -> Result<Address, TransferExecError> {
    parse_opt_addr(raw)
        .ok_or_else(|| TransferExecError::Config(format!("{label} not set / invalid")))
}

/// Run the allowlisted on-chain sequence for `plan`.
///
/// Stops on the first failed step and returns [`TransferExecError::Chain`] with
/// any hashes that already landed. `balances` re-checks the multi-step hot gas
/// floor (same gate as [`plan`]) so callers that skip planning still refuse.
pub async fn execute(
    cfg: &Config,
    hw: &HotWallet,
    nonce: &NonceManager,
    control: &ControlState,
    plan: &TransferPlan,
    balances: &Balances,
) -> Result<TransferResult, TransferExecError> {
    if control.is_killed() {
        return Err(TransferExecError::Killed);
    }
    if needs_hot_gas_floor(plan.from, plan.to) && balances.hot_eth < HOT_GAS_FLOOR_ETH {
        return Err(TransferExecError::Plan(TransferPlanError::BelowGasFloor));
    }

    let amount = U256::from((plan.amount_eth * 1e18) as u128);
    if amount.is_zero() {
        return Err(TransferExecError::Plan(
            TransferPlanError::AmountNonPositive,
        ));
    }

    let provider = hw
        .provider()
        .map_err(|e| TransferExecError::chain(format!("provider: {e}"), Vec::new()))?;
    let timeout = receipt_timeout(cfg);

    let mut txs: Vec<String> = Vec::new();

    match (plan.from, plan.to) {
        (FloatBucket::Hot, FloatBucket::V2) => {
            let v2 = require_addr(&cfg.swapper_v2_address, "SWAPPER_V2_ADDRESS")?;
            send_eth(&provider, hw, nonce, v2, amount, timeout, &mut txs).await?;
            // Load-balanced RPCs can return a receipt before every replica
            // sees the credit; wrap's WETH.deposit{value: amount} then reverts
            // with empty data ("0x") because balance < amount.
            wait_eth_balance(&provider, v2, amount, timeout, &txs).await?;
            let contract = RadarSwapperV2::new(v2, &provider);
            send_call(hw, nonce, contract.wrap(amount), "wrap", timeout, &mut txs).await?;
        }
        (FloatBucket::Hot, FloatBucket::V3) => {
            let v3 = require_addr(&cfg.swapper_address, "SWAPPER_ADDRESS")?;
            send_eth(&provider, hw, nonce, v3, amount, timeout, &mut txs).await?;
            // Load-balanced RPCs can return a receipt before every replica
            // sees the credit; wrap's WETH.deposit{value: amount} then reverts
            // with empty data ("0x") because balance < amount.
            wait_eth_balance(&provider, v3, amount, timeout, &txs).await?;
            let contract = RadarSwapper::new(v3, &provider);
            send_call(hw, nonce, contract.wrap(amount), "wrap", timeout, &mut txs).await?;
        }
        (FloatBucket::Hot, FloatBucket::V4) => {
            let v4 = require_addr(&cfg.swapper_v4_address, "SWAPPER_V4_ADDRESS")?;
            send_eth(&provider, hw, nonce, v4, amount, timeout, &mut txs).await?;
        }
        (FloatBucket::V2, FloatBucket::Hot) => {
            let v2 = require_addr(&cfg.swapper_v2_address, "SWAPPER_V2_ADDRESS")?;
            let contract = RadarSwapperV2::new(v2, &provider);
            send_call(
                hw,
                nonce,
                contract.sweepWeth(amount, hw.address),
                "sweepWeth",
                timeout,
                &mut txs,
            )
            .await?;
        }
        (FloatBucket::V3, FloatBucket::Hot) => {
            let v3 = require_addr(&cfg.swapper_address, "SWAPPER_ADDRESS")?;
            let contract = RadarSwapper::new(v3, &provider);
            send_call(
                hw,
                nonce,
                contract.sweepWeth(amount, hw.address),
                "sweepWeth",
                timeout,
                &mut txs,
            )
            .await?;
        }
        (FloatBucket::V4, FloatBucket::Hot) => {
            let v4 = require_addr(&cfg.swapper_v4_address, "SWAPPER_V4_ADDRESS")?;
            let contract = RadarSwapperV4::new(v4, &provider);
            send_call(
                hw,
                nonce,
                contract.sweepEth(amount, hw.address),
                "sweepEth",
                timeout,
                &mut txs,
            )
            .await?;
        }
        (FloatBucket::V3, FloatBucket::V4) => {
            let v3 = require_addr(&cfg.swapper_address, "SWAPPER_ADDRESS")?;
            let v4 = require_addr(&cfg.swapper_v4_address, "SWAPPER_V4_ADDRESS")?;
            let weth: Address = crate::detector::WETH
                .parse()
                .map_err(|_| TransferExecError::Config("WETH address const is invalid".into()))?;
            let v3c = RadarSwapper::new(v3, &provider);
            send_call(
                hw,
                nonce,
                v3c.sweepWeth(amount, hw.address),
                "sweepWeth",
                timeout,
                &mut txs,
            )
            .await?;
            let weth_c = IWETH::new(weth, &provider);
            send_call(
                hw,
                nonce,
                weth_c.withdraw(amount),
                "WETH.withdraw",
                timeout,
                &mut txs,
            )
            .await?;
            send_eth(&provider, hw, nonce, v4, amount, timeout, &mut txs).await?;
        }
        (FloatBucket::V4, FloatBucket::V3) => {
            let v3 = require_addr(&cfg.swapper_address, "SWAPPER_ADDRESS")?;
            let v4 = require_addr(&cfg.swapper_v4_address, "SWAPPER_V4_ADDRESS")?;
            let v4c = RadarSwapperV4::new(v4, &provider);
            send_call(
                hw,
                nonce,
                v4c.sweepEth(amount, hw.address),
                "sweepEth",
                timeout,
                &mut txs,
            )
            .await?;
            send_eth(&provider, hw, nonce, v3, amount, timeout, &mut txs).await?;
            wait_eth_balance(&provider, v3, amount, timeout, &txs).await?;
            let v3c = RadarSwapper::new(v3, &provider);
            send_call(hw, nonce, v3c.wrap(amount), "wrap", timeout, &mut txs).await?;
        }
        _ => return Err(TransferExecError::Plan(TransferPlanError::InvalidPair)),
    }

    tracing::info!(
        from = plan.from.as_str(),
        to = plan.to.as_str(),
        amount_eth = plan.amount_eth,
        ?txs,
        "wallet float transfer"
    );

    Ok(TransferResult {
        from: plan.from,
        to: plan.to,
        amount_eth: plan.amount_eth,
        preview: plan.preview.to_string(),
        txs,
    })
}

/// Poll until `addr` holds at least `min` native ETH (or `timeout`).
///
/// Needed after an ETH transfer that a subsequent `wrap` will spend: a receipt
/// can land on one Alchemy replica while `eth_estimateGas` for wrap still hits
/// a lagging peer where balance < amount — WETH.deposit then reverts with
/// empty data (`0x`), matching the Hot→V3 prod failure (2026-07-29).
async fn wait_eth_balance<P>(
    provider: &P,
    addr: Address,
    min: U256,
    timeout: Duration,
    txs: &[String],
) -> Result<(), TransferExecError>
where
    P: Provider<Http<Client>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last = U256::ZERO;
    loop {
        match provider.get_balance(addr).await {
            Ok(bal) => {
                last = bal;
                if bal >= min {
                    return Ok(());
                }
            }
            Err(e) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(TransferExecError::chain(
                        format!("balance poll for {addr} failed before wrap: {e}"),
                        txs.to_vec(),
                    ));
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(TransferExecError::chain(
                format!("timed out waiting for {addr} ETH >= {min} before wrap (have {last})"),
                txs.to_vec(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn send_eth<P>(
    provider: &P,
    hw: &HotWallet,
    nonce_mgr: &NonceManager,
    to: Address,
    amount: U256,
    timeout: Duration,
    txs: &mut Vec<String>,
) -> Result<(), TransferExecError>
where
    P: Provider<Http<Client>>,
{
    let n = nonce_mgr.reserve();
    let tx = TransactionRequest::default()
        .with_to(to)
        .with_value(amount)
        .with_nonce(n);
    // Give the nonce back only when the tx never left the machine (send
    // failed). After broadcast a pending tx occupies it — same posture as
    // executor.
    match provider.send_transaction(tx).await {
        Ok(pending) => {
            nonce_mgr.commit(n);
            let hash_hint = format!("{:?}", pending.tx_hash());
            match pending.with_timeout(Some(timeout)).get_receipt().await {
                Ok(receipt) => {
                    let hash = format!("{:?}", receipt.transaction_hash);
                    if !receipt.status() {
                        return Err(TransferExecError::chain(
                            format!("ETH transfer reverted: {hash}"),
                            txs.clone(),
                        ));
                    }
                    txs.push(hash);
                    Ok(())
                }
                Err(e) => Err(TransferExecError::chain(
                    format!("ETH transfer receipt ({hash_hint}): {e}"),
                    txs.clone(),
                )),
            }
        }
        Err(e) => {
            nonce_mgr.abandon(n);
            let _ = nonce_mgr.resync(hw).await;
            Err(TransferExecError::chain(
                format!("ETH transfer send failed (nonce={n}): {e}"),
                txs.clone(),
            ))
        }
    }
}

async fn send_call<P, C>(
    hw: &HotWallet,
    nonce_mgr: &NonceManager,
    call: SolCallBuilder<Http<Client>, &P, C>,
    label: &str,
    timeout: Duration,
    txs: &mut Vec<String>,
) -> Result<(), TransferExecError>
where
    P: Provider<Http<Client>>,
    C: SolCall,
{
    let n = nonce_mgr.reserve();
    // Explicit `.from` — estimate_gas inside send() skips the wallet filler
    // (same class of bug as executor.rs 3cbbdc6 / NotOwner on onlyOwner).
    match call.from(hw.address).nonce(n).send().await {
        Ok(pending) => {
            nonce_mgr.commit(n);
            let hash_hint = format!("{:?}", pending.tx_hash());
            match pending.with_timeout(Some(timeout)).get_receipt().await {
                Ok(receipt) => {
                    let hash = format!("{:?}", receipt.transaction_hash);
                    if !receipt.status() {
                        return Err(TransferExecError::chain(
                            format!("{label} reverted: {hash}"),
                            txs.clone(),
                        ));
                    }
                    txs.push(hash);
                    Ok(())
                }
                Err(e) => Err(TransferExecError::chain(
                    format!("{label} receipt ({hash_hint}): {e}"),
                    txs.clone(),
                )),
            }
        }
        Err(e) => {
            nonce_mgr.abandon(n);
            let _ = nonce_mgr.resync(hw).await;
            Err(TransferExecError::chain(
                format!("{label} send failed (nonce={n}): {e}"),
                txs.clone(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_previews_are_stable() {
        assert_eq!(
            preview(FloatBucket::Hot, FloatBucket::V2).unwrap(),
            "Hot → V2: send ETH, then wrap"
        );
        assert_eq!(
            preview(FloatBucket::Hot, FloatBucket::V3).unwrap(),
            "Hot → V3: send ETH, then wrap"
        );
        assert_eq!(
            preview(FloatBucket::Hot, FloatBucket::V4).unwrap(),
            "Hot → V4: send ETH"
        );
        assert_eq!(
            preview(FloatBucket::V2, FloatBucket::Hot).unwrap(),
            "V2 → Hot: sweep WETH"
        );
        assert_eq!(
            preview(FloatBucket::V3, FloatBucket::Hot).unwrap(),
            "V3 → Hot: sweep WETH"
        );
        assert_eq!(
            preview(FloatBucket::V4, FloatBucket::Hot).unwrap(),
            "V4 → Hot: sweep ETH"
        );
        assert_eq!(
            preview(FloatBucket::V3, FloatBucket::V4).unwrap(),
            "V3 → V4: sweep WETH, unwrap on hot, send ETH"
        );
        assert_eq!(
            preview(FloatBucket::V4, FloatBucket::V3).unwrap(),
            "V4 → V3: sweep ETH, send to V3, wrap"
        );
    }

    #[test]
    fn same_bucket_and_unknown_pairs_are_rejected() {
        assert!(matches!(
            preview(FloatBucket::Hot, FloatBucket::Hot),
            Err(TransferPlanError::SameBucket)
        ));
    }

    #[test]
    fn spendable_hot_subtracts_gas_floor() {
        assert!((spendable(FloatBucket::Hot, 0.1, 0.0, 0.0, 0.0) - 0.095).abs() < 1e-12);
        assert_eq!(spendable(FloatBucket::Hot, 0.004, 0.0, 0.0, 0.0), 0.0);
        assert_eq!(spendable(FloatBucket::V2, 1.0, 0.15, 0.0, 0.0), 0.15);
        assert_eq!(spendable(FloatBucket::V3, 1.0, 0.0, 0.2, 0.0), 0.2);
        assert_eq!(spendable(FloatBucket::V4, 1.0, 0.0, 0.0, 0.3), 0.3);
    }

    #[test]
    fn plan_refuses_amount_above_spendable_and_non_positive() {
        let bal = Balances {
            hot_eth: 0.1,
            v2_weth: 0.04,
            v3_weth: 0.05,
            v4_eth: 0.02,
        };
        assert!(matches!(
            plan(FloatBucket::V3, FloatBucket::Hot, 0.06, &bal),
            Err(TransferPlanError::ExceedsSpendable)
        ));
        assert!(matches!(
            plan(FloatBucket::Hot, FloatBucket::V4, 0.0, &bal),
            Err(TransferPlanError::AmountNonPositive)
        ));
        assert!(plan(FloatBucket::Hot, FloatBucket::V3, 0.05, &bal).is_ok());
        assert!(plan(FloatBucket::Hot, FloatBucket::V2, 0.05, &bal).is_ok());
        assert!(plan(FloatBucket::V2, FloatBucket::Hot, 0.04, &bal).is_ok());
    }

    #[test]
    fn plan_refuses_multi_step_when_hot_below_gas_floor() {
        let bal = Balances {
            hot_eth: 0.001,
            v2_weth: 0.5,
            v3_weth: 0.5,
            v4_eth: 0.5,
        };
        assert!(matches!(
            plan(FloatBucket::V3, FloatBucket::V4, 0.1, &bal),
            Err(TransferPlanError::BelowGasFloor)
        ));
        assert!(matches!(
            plan(FloatBucket::V4, FloatBucket::V3, 0.1, &bal),
            Err(TransferPlanError::BelowGasFloor)
        ));
        // Single-step V2/V3→Hot does not need intermediate hot gas.
        assert!(plan(FloatBucket::V2, FloatBucket::Hot, 0.1, &bal).is_ok());
        assert!(plan(FloatBucket::V3, FloatBucket::Hot, 0.1, &bal).is_ok());
    }

    #[test]
    fn transfer_exec_error_status_codes() {
        assert_eq!(TransferExecError::Killed.status(), 409);
        assert_eq!(TransferExecError::NoWallet.status(), 409);
        assert_eq!(
            TransferExecError::Plan(TransferPlanError::ExceedsSpendable).status(),
            400
        );
        assert_eq!(TransferExecError::Chain("boom".into()).status(), 502);
    }

    #[test]
    fn chain_failure_preserves_partial_txs() {
        let err = TransferExecError::chain("wrap failed", vec!["0xabc".into()]);
        assert_eq!(err.status(), 502);
        assert_eq!(err.txs(), &["0xabc".to_string()]);
        assert_eq!(err.message(), "wrap failed");
    }
}
