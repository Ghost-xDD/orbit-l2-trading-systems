pub mod ingestion;
pub mod swaps;

use alloy::primitives::{Address, B256, U256};
use alloy::providers::{Provider, ProviderBuilder, RootProvider};
use alloy::pubsub::PubSubFrontend;
use alloy::rpc::types::BlockId;
use alloy::sol;
use alloy::transports::http::{reqwest::Client, Http};
use anyhow::Result;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub async fn ws_provider(url: &str) -> Result<RootProvider<PubSubFrontend>> {
    let ws = alloy::providers::WsConnect::new(url);
    Ok(ProviderBuilder::new().on_ws(ws).await?)
}

pub type HttpProvider = RootProvider<Http<Client>>;

fn provider_registry() -> &'static Mutex<HashMap<String, HttpProvider>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, HttpProvider>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A process-shared HTTP provider for `url`.
///
/// Every `ProviderBuilder::new().on_http(...)` builds a fresh `reqwest::Client`
/// with its own empty connection pool, so a caller that builds one per request
/// pays a TCP+TLS handshake on every call. Measured against the production
/// endpoint from the prod box: ~32ms for a call on a fresh connection vs ~8.5ms
/// once the connection is warm. Concurrent batches suffer worst — they cannot
/// share a warm connection and open several, each paying the handshake, which
/// is what made `venues::plan_sim`'s "concurrent" prefetch cost 136-202ms.
/// Providers clone cheaply and share the underlying client, so they are
/// memoized per URL here.
///
/// **Not for `AlloyDB`.** `venues::sim` and `safety::simulate` drive RPC from a
/// private current-thread runtime that is dropped when the simulation returns.
/// Pooled connections are bound to the runtime that established them, so
/// handing a shared client to a dying runtime would leave dead connections
/// behind for every later caller. Those two sites keep constructing their own
/// providers, and already get reuse across a single simulation's fetches.
pub fn http_provider(url: &str) -> Result<HttpProvider> {
    // Parse before locking so a bad URL never touches the registry.
    let parsed = url.parse()?;
    let mut registry = provider_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = registry.get(url) {
        return Ok(existing.clone());
    }
    let provider: HttpProvider = ProviderBuilder::new().on_http(parsed);
    registry.insert(url.to_string(), provider.clone());
    Ok(provider)
}

/// Resolve the `from` (sender EOA) of a transaction by hash. Used to
/// attribute a `PoolCreated` transaction to the deployer address that
/// triggered it (see `main::run_ingestion`'s deployer capture and
/// `pipeline::run`'s deployer-blocklist check — `docs/EDGE-ANALYSIS.md` §7).
/// Same pattern as `funding::resolve_originator`'s identical need for a swap
/// tx's true originator; lives here rather than in `funding` since this is a
/// generic chain primitive, not funding-specific business logic. `None` if
/// the tx can't be found yet (propagation gap / reorg) — not an error, the
/// caller just proceeds without a resolved deployer.
pub async fn resolve_tx_sender(rpc: &str, tx_hash: B256) -> Result<Option<Address>> {
    let provider = http_provider(rpc)?;
    let tx = provider.get_transaction_by_hash(tx_hash).await?;
    Ok(tx.map(|t| t.from))
}

sol! {
    #[sol(rpc)]
    contract IERC20 {
        function balanceOf(address who) external view returns (uint256);
        function totalSupply() external view returns (uint256);
        function symbol() external view returns (string);
    }
}

sol! {
    #[sol(rpc)]
    contract IUniswapV3Pool {
        function slot0() external view returns (
            uint160 sqrtPriceX96,
            int24 tick,
            uint16 observationIndex,
            uint16 observationCardinality,
            uint16 observationCardinalityNext,
            uint8 feeProtocol,
            bool unlocked
        );
    }
}

/// Convert a Uniswap V3 `sqrtPriceX96` into "meme-token price, denominated in
/// WETH". `sqrtPriceX96 = sqrt(P) * 2^96`, where `P` is the price of token1 in
/// terms of token0 (raw base units) — squaring and un-scaling recovers `P`;
/// `weth_is_token0` then picks which side of that ratio WETH sits on and
/// inverts if needed.
///
/// Assumes both tokens use 18 decimals. True for WETH and every meme token
/// observed on this chain so far; no `decimals()` read happens anywhere else
/// in this codebase either (e.g. `safety::simulate`'s amounts are all
/// wei-denominated on that same assumption) — if a non-18-decimal token ever
/// shows up, this (and the rest of the pipeline) would need a `decimals()`
/// read added.
///
/// Precision note: round-trips `sqrtPriceX96` through a decimal-string parse
/// into `f64` (~15-17 significant digits). That's fine for scoring/labelling
/// — nothing here moves funds; the honeypot sim and real swaps use exact
/// on-chain integer math regardless of this helper. Returns `0.0` (rather
/// than panicking or returning NaN/Inf) on any degenerate input, so a caller
/// gets a clearly-wrong-looking sentinel instead of a poisoned float.
pub fn weth_price_from_sqrt_price_x96(sqrt_price_x96: U256, weth_is_token0: bool) -> f64 {
    let sqrt_price: f64 = sqrt_price_x96.to_string().parse().unwrap_or(0.0);
    let ratio = sqrt_price / 2f64.powi(96); // sqrt(P)
    let price = ratio * ratio; // P = token1/token0, raw base units
    if price <= 0.0 || !price.is_finite() {
        return 0.0;
    }
    if weth_is_token0 {
        // P = meme(token1) per weth(token0) -> invert for weth per meme.
        1.0 / price
    } else {
        // P = weth(token1) per meme(token0) -> already weth per meme.
        price
    }
}

/// Live "meme-token price, denominated in WETH" read directly from the pool's
/// current `slot0()` — used by the outcome tracker to get a *current* price to
/// compare against the pinned launch-time baseline (see
/// `Store::set_launch_price` / `outcomes::evaluate_token`). Deliberately a
/// fresh RPC read (not swap-derived) so it works even during a quiet period
/// with no recent trades — unlike the pinned baseline itself, which is
/// necessarily swap-derived (see `pipeline::run`'s doc comment for why a
/// `slot0()` read at the literal launch block would be meaningless on this
/// chain: pools launch with 0 WETH).
pub async fn pool_price_weth_per_token(
    rpc: &str,
    pool: Address,
    weth_is_token0: bool,
) -> Result<f64> {
    let provider = http_provider(rpc)?;
    let contract = IUniswapV3Pool::new(pool, &provider);
    let slot0 = contract.slot0().call().await?;
    Ok(weth_price_from_sqrt_price_x96(
        U256::from(slot0.sqrtPriceX96),
        weth_is_token0,
    ))
}

/// `eth_getCode` of `addr` (the token's runtime bytecode).
pub async fn get_code(rpc: &str, addr: Address) -> Result<Vec<u8>> {
    let provider = http_provider(rpc)?;
    let code = provider.get_code_at(addr).await?;
    Ok(code.to_vec())
}

/// WETH balance held by the pool, in wei (`WETH.balanceOf(pool)`), saturated
/// into `u128` (pool WETH will never plausibly exceed `u128::MAX`).
pub async fn pool_weth_balance(rpc: &str, weth: Address, pool: Address) -> Result<u128> {
    pool_erc20_balance(rpc, weth, pool).await
}

/// Meme-token balance held by the pool, in base units (`token.balanceOf(pool)`),
/// saturated into `u128`. Paired with [`pool_weth_balance`] to tell an LP-pull
/// rug apart from an ordinary large sell: a sell pushes tokens INTO the pool
/// (token balance rises) while pulling WETH out, whereas removing liquidity
/// drains BOTH sides together — see `manager`'s rug check.
pub async fn pool_token_balance(rpc: &str, token: Address, pool: Address) -> Result<u128> {
    pool_erc20_balance(rpc, token, pool).await
}

async fn pool_erc20_balance(rpc: &str, erc20: Address, holder: Address) -> Result<u128> {
    let provider = http_provider(rpc)?;
    let erc = IERC20::new(erc20, &provider);
    let bal = erc.balanceOf(holder).call().await?._0;
    Ok(u128::try_from(bal).unwrap_or(u128::MAX))
}

/// Token's total supply, in whole-token units (assumes 18 decimals — same
/// assumption used everywhere else in this codebase, see
/// [`weth_price_from_sqrt_price_x96`]'s doc comment). A static ERC-20
/// property: safe to fetch once per token (see `pipeline::run`, right after
/// the gate passes) and never re-fetch, unlike [`pool_token_supply_pct`]
/// which genuinely changes over time. Feeds the entry-MC gate
/// (`docs/EDGE-ANALYSIS.md` §13) and `launches.total_supply`.
pub async fn token_total_supply(rpc: &str, token: Address) -> Result<f64> {
    let provider = http_provider(rpc)?;
    let erc = IERC20::new(token, &provider);
    let supply = erc.totalSupply().call().await?._0;
    Ok(supply.to_string().parse().unwrap_or(0.0) / 1e18)
}

/// Best-effort token display symbol for the dashboard (address remains the
/// real identity everywhere else). Tries, in order:
///   1. On-chain ERC-20 `symbol()` via raw `eth_call` (ABI `string` *or*
///      legacy `bytes32`)
///   2. GMGN OpenAPI `/v1/token/info` when `gmgn_api_key` is `Some` (requires
///      a paid/exist-auth `GMGN_API_KEY` — same key `gmgn-cli` uses)
///
/// `Ok(None)` — not an `Err` — when every source misses. Callers must never
/// block ingestion/copy on this; leave the symbol unset and fall back to the
/// short address.
pub async fn resolve_token_symbol(
    rpc: &str,
    token: Address,
    gmgn_api_key: Option<&str>,
) -> Result<Option<String>> {
    match token_symbol(rpc, token).await {
        Ok(Some(s)) => return Ok(Some(s)),
        Ok(None) => {}
        Err(e) => tracing::debug!(?token, ?e, "on-chain token_symbol failed"),
    }
    let Some(key) = gmgn_api_key.map(str::trim).filter(|k| !k.is_empty()) else {
        return Ok(None);
    };
    match gmgn_token_symbol(key, &format!("{token}")).await {
        Ok(s) => Ok(s),
        Err(e) => {
            tracing::debug!(?token, ?e, "gmgn token_symbol failed");
            Ok(None)
        }
    }
}

/// Best-effort on-chain `symbol()` read. Uses a raw `eth_call` so both the
/// modern ABI `string` return and the legacy `bytes32` return decode cleanly
/// (the typed `IERC20::symbol()` path only accepts `string`, which is why
/// some real tokens previously stayed blank even though `eth_call` succeeded).
pub async fn token_symbol(rpc: &str, token: Address) -> Result<Option<String>> {
    let provider = http_provider(rpc)?;
    // selector = keccak256("symbol()")[:4] = 0x95d89b41
    let req = alloy::rpc::types::TransactionRequest::default()
        .to(token)
        .input(alloy::primitives::Bytes::from_static(&[0x95, 0xd8, 0x9b, 0x41]).into());
    let out = provider.call(&req).await?;
    Ok(decode_symbol_bytes(out.as_ref()))
}

/// GMGN OpenAPI token info (exist-auth: `X-APIKEY` + timestamp + client_id).
/// Host: `https://openapi.gmgn.ai/v1/token/info`. Requires `GMGN_API_KEY`.
async fn gmgn_token_symbol(api_key: &str, token_address: &str) -> Result<Option<String>> {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let client_id = uuid::Uuid::new_v4();
    let url = format!(
        "https://openapi.gmgn.ai/v1/token/info?chain=robinhood&address={token_address}&timestamp={timestamp}&client_id={client_id}"
    );
    let client = Client::new();
    let res = client
        .get(&url)
        .header("X-APIKEY", api_key)
        .header("Content-Type", "application/json")
        .header("User-Agent", "radar-core/token-symbol")
        .send()
        .await?;
    if !res.status().is_success() {
        anyhow::bail!("gmgn token info returned {}", res.status());
    }
    let body: serde_json::Value = res.json().await?;
    // CLI returns either the bare object or `{ data: {...} }` depending on
    // wrapper version — accept both.
    let obj = body.get("data").unwrap_or(&body);
    let symbol = obj
        .get("symbol")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 32)
        .map(str::to_string);
    Ok(symbol)
}

/// Decode a raw `symbol()` eth_call payload into a printable ticker.
pub(crate) fn decode_symbol_bytes(raw: &[u8]) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    // Legacy tokens: bare bytes32 (exactly 32 bytes, no ABI head).
    if raw.len() == 32 {
        return sanitize_symbol(std::str::from_utf8(trim_nul(raw)).ok()?);
    }
    // ABI dynamic string: offset (32) + length (32) + data.
    if raw.len() >= 64 {
        let offset = U256::from_be_slice(&raw[0..32]);
        if offset == U256::from(32u64) {
            let len = U256::from_be_slice(&raw[32..64]);
            let n = usize::try_from(len).ok()?;
            if n == 0 || n > 32 || raw.len() < 64 + n {
                // Fall through — might still be a mis-shaped bytes32-in-ABI.
            } else {
                return sanitize_symbol(std::str::from_utf8(&raw[64..64 + n]).ok()?);
            }
        }
    }
    // Last resort: trim NULs and take printable UTF-8 prefix.
    sanitize_symbol(std::str::from_utf8(trim_nul(raw)).ok()?)
}

fn trim_nul(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..end]
}

fn sanitize_symbol(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return None;
    }
    // Reject control chars / obvious garbage from a bad decode.
    if !trimmed.chars().all(|c| !c.is_control()) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Percentage of the token's total supply currently sitting in the pool:
/// `token.balanceOf(pool) * 100 / token.totalSupply()`. Returns 0 if supply is
/// 0, and clamps to 100.
///
/// CAVEAT: on this chain this value only ever *decreases* after launch —
/// every buy pulls tokens out of the pool — so a `latest` read of an
/// already-trading token systematically understates how much supply the team
/// actually put in at launch. Callers that care about the launch-time
/// allocation (the safety gate's distribution check) should capture this at
/// gate time (within ~1-2s of `PoolCreated`) and pin it through any re-gate,
/// or use [`pool_token_supply_pct_at_block`] to reconstruct it after the
/// fact — see `pipeline::run_gate`'s `pinned_supply_pct` parameter.
pub async fn pool_token_supply_pct(rpc: &str, token: Address, pool: Address) -> Result<u8> {
    pool_token_supply_pct_impl(rpc, token, pool, None).await
}

/// Same as [`pool_token_supply_pct`], but pinned to a specific historical
/// `block` instead of `latest`. Used to reconstruct a launch-time allocation
/// for a token discovered long after the fact (e.g. the `gate_check` CLI
/// spot-checking a token seen on X).
pub async fn pool_token_supply_pct_at_block(
    rpc: &str,
    token: Address,
    pool: Address,
    block: u64,
) -> Result<u8> {
    pool_token_supply_pct_impl(rpc, token, pool, Some(BlockId::from(block))).await
}

async fn pool_token_supply_pct_impl(
    rpc: &str,
    token: Address,
    pool: Address,
    block: Option<BlockId>,
) -> Result<u8> {
    let provider = http_provider(rpc)?;
    let erc = IERC20::new(token, &provider);
    let (bal, supply) = match block {
        Some(b) => (
            erc.balanceOf(pool).block(b).call().await?._0,
            erc.totalSupply().block(b).call().await?._0,
        ),
        None => (
            erc.balanceOf(pool).call().await?._0,
            erc.totalSupply().call().await?._0,
        ),
    };
    if supply.is_zero() {
        return Ok(0);
    }
    let pct = bal.saturating_mul(U256::from(100u64)) / supply;
    Ok(u8::try_from(pct).unwrap_or(100))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_symbol_bytes_reads_abi_string() {
        // eth_call result for SPINOR (string "SPINOR")
        let hex = "000000000000000000000000000000000000000000000000000000000000002000000000000000000000000000000000000000000000000000000000000000065350494e4f520000000000000000000000000000000000000000000000000000";
        let raw = hex::decode(hex).unwrap();
        assert_eq!(decode_symbol_bytes(&raw).as_deref(), Some("SPINOR"));
    }

    #[test]
    fn decode_symbol_bytes_reads_bytes32() {
        let mut raw = [0u8; 32];
        raw[..4].copy_from_slice(b"PEPE");
        assert_eq!(decode_symbol_bytes(&raw).as_deref(), Some("PEPE"));
    }

    #[test]
    fn decode_symbol_bytes_rejects_empty() {
        assert_eq!(decode_symbol_bytes(&[]), None);
    }

    /// sqrtPriceX96 = 2^96 exactly encodes P = 1 (1 token1 per token0) —
    /// regardless of which side WETH is on, a 1:1 pool should price the meme
    /// token at exactly 1 WETH.
    fn one_to_one_sqrt_price() -> U256 {
        U256::from(1u128) << 96
    }

    #[test]
    fn parity_price_is_one_either_orientation() {
        let p = one_to_one_sqrt_price();
        assert!((weth_price_from_sqrt_price_x96(p, true) - 1.0).abs() < 1e-9);
        assert!((weth_price_from_sqrt_price_x96(p, false) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn weth_as_token0_inverts_the_raw_ratio() {
        // P = 4 (4 token1 per token0): sqrt(P) = 2 -> sqrt_price_x96 = 2 * 2^96.
        let sqrt_price_x96 = U256::from(2u128) << 96;
        // weth_is_token0: P = meme(token1)/weth(token0) = 4 meme per weth ->
        // price of meme in weth = 1/4.
        let price = weth_price_from_sqrt_price_x96(sqrt_price_x96, true);
        assert!((price - 0.25).abs() < 1e-9, "expected 0.25, got {price}");
    }

    #[test]
    fn weth_as_token1_uses_the_raw_ratio_directly() {
        // Same sqrt_price_x96 (P = 4), but WETH is token1 this time: P is
        // already weth(token1)/meme(token0) = 4 weth per meme, directly.
        let sqrt_price_x96 = U256::from(2u128) << 96;
        let price = weth_price_from_sqrt_price_x96(sqrt_price_x96, false);
        assert!((price - 4.0).abs() < 1e-9, "expected 4.0, got {price}");
    }

    #[test]
    fn zero_sqrt_price_is_a_safe_zero_not_infinity_or_panic() {
        assert_eq!(weth_price_from_sqrt_price_x96(U256::ZERO, true), 0.0);
        assert_eq!(weth_price_from_sqrt_price_x96(U256::ZERO, false), 0.0);
    }
}
