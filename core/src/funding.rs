//! Funding-source resolution (Milestone 2).
//!
//! On a young chain the dominant scam is the **bundle**: one actor funds many
//! fresh wallets and has them all buy the same token to fake a crowd. To the
//! swap feed that looks like N distinct buyers; tracing each buyer back to who
//! *funded* it collapses the disguise — 20 wallets, one funder, one actor.
//!
//! Two hops per buyer, both off the hot path (see `run_funding_resolver`):
//!   1. **True originator** — `SwapEvent.trader` is the swap `recipient`, which
//!      is frequently a router/aggregator, not the buyer. `eth_getTransactionByHash`
//!      on the swap's tx gives the real `from` (the EOA that actually paid).
//!   2. **First funder** — the originator's *earliest* inbound ETH/WETH transfer
//!      via Alchemy's `alchemy_getAssetTransfers` (unlocked by the PAYG upgrade).
//!      A fresh wallet's first inbound value is who seeded it.
//!
//! The (originator → funder) edge is cached write-once in `wallet_funding_edges`
//! (a funder never changes), so it is resolved at most once per wallet ever and
//! reused across every launch that wallet touches.

use crate::config::Config;
use crate::execution::pick_rpc;
use crate::store::Store;
use alloy::primitives::Address;
use alloy::providers::{Provider, ProviderBuilder};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::sync::Semaphore;

/// How many buyer resolutions may be in flight at once. Each is 1–2 RPC calls
/// off the hot path; a bundle of ~20 buys shouldn't stampede the endpoint, but
/// resolution should still keep up with a lively launch window.
const RESOLVE_CONCURRENCY: usize = 6;

/// A request to resolve who funded the buyer behind a swap. Carries the swap's
/// transaction hash (to recover the true originator) plus a per-launch reply
/// channel the resolver answers on, so results flow back into that launch's
/// accumulator without the resolver knowing anything about scoring.
#[derive(Debug, Clone)]
pub struct FundingRequest {
    pub tx_hash: String,
    pub reply: mpsc::Sender<FundingResult>,
}

/// A resolved funding edge for one buyer: the true originator (buyer EOA) and
/// the wallet that first funded it. Both lowercased.
#[derive(Debug, Clone)]
pub struct FundingResult {
    pub buyer: String,
    pub funder: String,
}

/// Resolve the true originator (the `from` EOA that paid for the tx) of a swap
/// transaction. `None` if the tx can't be found (reorg/propagation gap).
async fn resolve_originator(rpc: &str, tx_hash: &str) -> anyhow::Result<Option<Address>> {
    let hash: alloy::primitives::B256 = tx_hash.parse()?;
    let provider = ProviderBuilder::new().on_http(rpc.parse()?);
    let tx = provider.get_transaction_by_hash(hash).await?;
    Ok(tx.map(|t| t.from))
}

/// Resolve `wallet`'s first inbound ETH/WETH funder via Alchemy's Transfers
/// API. Asks for the earliest external (native ETH) or ERC-20 transfers *to*
/// the wallet and returns the first that is genuine funding (see
/// [`parse_first_funder`]). `None` if the wallet has no qualifying inbound
/// transfer (e.g. funded via an unsupported path, or the API returns nothing).
async fn resolve_first_funder(
    rpc: &str,
    wallet: Address,
    weth: Address,
) -> anyhow::Result<Option<Address>> {
    let provider = ProviderBuilder::new().on_http(rpc.parse()?);
    // `order: asc` + a small `maxCount` gives us the earliest inbound transfers;
    // we scan them in order for the first real funding edge. We deliberately do
    // NOT filter by `contractAddresses` here (that would drop native-ETH
    // `external` transfers); the asset filtering happens in `parse_first_funder`.
    let params = serde_json::json!([{
        "toAddress": format!("{wallet:#x}"),
        "category": ["external", "erc20"],
        "order": "asc",
        "maxCount": "0xa",
        "excludeZeroValue": true,
        "withMetadata": false
    }]);
    let resp: serde_json::Value = provider
        .raw_request("alchemy_getAssetTransfers".into(), params)
        .await?;
    Ok(parse_first_funder(&resp, wallet, weth))
}

/// Pure parse of an `alchemy_getAssetTransfers` response: the first inbound
/// transfer (results are `order: asc`, i.e. earliest first) that is real
/// funding — native ETH (`asset == "ETH"`) or WETH (`rawContract.address`
/// matches `weth`) — from a non-zero address that isn't the wallet itself.
/// Split out from the RPC call so it is unit-testable against canned JSON.
fn parse_first_funder(resp: &serde_json::Value, wallet: Address, weth: Address) -> Option<Address> {
    let transfers = resp.get("transfers")?.as_array()?;
    let weth_str = format!("{weth:#x}");
    for t in transfers {
        let Some(from) = t.get("from").and_then(|v| v.as_str()) else {
            continue;
        };
        let Ok(from_addr) = from.parse::<Address>() else {
            continue;
        };
        if from_addr == Address::ZERO || from_addr == wallet {
            continue;
        }
        let asset = t.get("asset").and_then(|v| v.as_str()).unwrap_or("");
        let contract = t
            .get("rawContract")
            .and_then(|c| c.get("address"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let is_eth = asset.eq_ignore_ascii_case("ETH");
        let is_weth = contract.eq_ignore_ascii_case(&weth_str);
        if is_eth || is_weth {
            return Some(from_addr);
        }
    }
    None
}

/// Resolve one funding request and answer on its reply channel. Best-effort:
/// any RPC error is logged and dropped (funding is enrichment, never on the
/// critical path). Checks the `wallet_funding_edges` cache before paying for
/// the Transfers-API call, and writes the edge back write-once on a miss.
async fn resolve_one(rpc: &str, weth: Address, store: &Store, req: FundingRequest) {
    let originator = match resolve_originator(rpc, &req.tx_hash).await {
        Ok(Some(a)) => a,
        Ok(None) => return, // tx not found yet; a later buy re-requests
        Err(e) => {
            tracing::debug!(tx = %req.tx_hash, ?e, "funding: originator lookup failed");
            return;
        }
    };
    let originator_str = format!("{originator:#x}");

    // Cache hit: funder already known for this wallet (immutable).
    let funder_str = match store.get_funding_edge(&originator_str).await {
        Ok(Some(f)) => f,
        Ok(None) => {
            let funder = match resolve_first_funder(rpc, originator, weth).await {
                Ok(Some(f)) => f,
                Ok(None) => return, // no qualifying inbound transfer found
                Err(e) => {
                    tracing::debug!(wallet = %originator_str, ?e, "funding: funder lookup failed");
                    return;
                }
            };
            let funder_str = format!("{funder:#x}");
            if let Err(e) = store
                .upsert_funding_edge(&originator_str, &funder_str)
                .await
            {
                tracing::debug!(wallet = %originator_str, ?e, "funding: edge cache write failed");
            }
            funder_str
        }
        Err(e) => {
            tracing::debug!(wallet = %originator_str, ?e, "funding: edge cache read failed");
            return;
        }
    };

    // Answer the originating launch (dropped receiver = window closed, fine).
    let _ = req
        .reply
        .send(FundingResult {
            buyer: originator_str,
            funder: funder_str,
        })
        .await;
}

/// Background funding-resolution worker. Drains `rx` and resolves each request
/// with bounded concurrency, so a slow lookup can't stall the queue and a burst
/// of buys can't stampede the RPC endpoint. Runs for the life of the process
/// (the sender is held by the ingestion task); never on the scoring hot path.
///
/// Requires an Alchemy endpoint — `alchemy_getAssetTransfers` is Alchemy-only —
/// so `main` only spawns this (and hands out senders) when Alchemy is
/// configured; a keyless dev run resolves nothing and funding stays unresolved,
/// exactly as before M2.
pub async fn run_funding_resolver(
    cfg: Config,
    store: Store,
    mut rx: mpsc::Receiver<FundingRequest>,
) {
    let rpc = pick_rpc(&cfg);
    let weth: Address = match crate::detector::WETH.parse() {
        Ok(w) => w,
        Err(e) => {
            tracing::error!(?e, "funding resolver: bad WETH address; disabling");
            return;
        }
    };
    let sem = Arc::new(Semaphore::new(RESOLVE_CONCURRENCY));
    tracing::info!("funding resolver started");
    while let Some(req) = rx.recv().await {
        let permit = match Arc::clone(&sem).acquire_owned().await {
            Ok(p) => p,
            Err(_) => break, // semaphore closed — shutting down
        };
        let rpc = rpc.clone();
        let store = store.clone();
        tokio::spawn(async move {
            let _permit = permit; // held until the resolution completes
            resolve_one(&rpc, weth, &store, req).await;
        });
    }
    tracing::warn!("funding resolver channel closed; exiting");
}

#[cfg(test)]
mod tests {
    use super::*;

    const WETH: &str = "0x0bd7d308f8e1639fab988df18a8011f41eacad73";
    const WALLET: &str = "0x1111111111111111111111111111111111111111";
    const FUNDER: &str = "0x2222222222222222222222222222222222222222";

    fn weth() -> Address {
        WETH.parse().unwrap()
    }
    fn wallet() -> Address {
        WALLET.parse().unwrap()
    }

    #[test]
    fn picks_first_native_eth_funder() {
        let resp = serde_json::json!({
            "transfers": [
                { "from": FUNDER, "asset": "ETH", "rawContract": { "address": null } },
                { "from": "0x3333333333333333333333333333333333333333", "asset": "ETH" }
            ]
        });
        assert_eq!(
            parse_first_funder(&resp, wallet(), weth()),
            Some(FUNDER.parse().unwrap())
        );
    }

    #[test]
    fn picks_weth_funder_by_contract() {
        let resp = serde_json::json!({
            "transfers": [
                { "from": FUNDER, "asset": "WETH", "rawContract": { "address": WETH } }
            ]
        });
        assert_eq!(
            parse_first_funder(&resp, wallet(), weth()),
            Some(FUNDER.parse().unwrap())
        );
    }

    #[test]
    fn skips_unrelated_erc20_airdrops() {
        // An inbound USDC transfer is not funding — skip it and take the later ETH.
        let resp = serde_json::json!({
            "transfers": [
                { "from": "0x4444444444444444444444444444444444444444", "asset": "USDC",
                  "rawContract": { "address": "0x5555555555555555555555555555555555555555" } },
                { "from": FUNDER, "asset": "ETH" }
            ]
        });
        assert_eq!(
            parse_first_funder(&resp, wallet(), weth()),
            Some(FUNDER.parse().unwrap())
        );
    }

    #[test]
    fn skips_zero_and_self_from() {
        let resp = serde_json::json!({
            "transfers": [
                { "from": "0x0000000000000000000000000000000000000000", "asset": "ETH" },
                { "from": WALLET, "asset": "ETH" },
                { "from": FUNDER, "asset": "ETH" }
            ]
        });
        assert_eq!(
            parse_first_funder(&resp, wallet(), weth()),
            Some(FUNDER.parse().unwrap())
        );
    }

    #[test]
    fn none_when_no_qualifying_transfer() {
        let resp = serde_json::json!({ "transfers": [] });
        assert_eq!(parse_first_funder(&resp, wallet(), weth()), None);

        let only_airdrop = serde_json::json!({
            "transfers": [
                { "from": FUNDER, "asset": "USDC",
                  "rawContract": { "address": "0x5555555555555555555555555555555555555555" } }
            ]
        });
        assert_eq!(parse_first_funder(&only_airdrop, wallet(), weth()), None);
    }

    #[test]
    fn none_when_transfers_key_missing() {
        assert_eq!(
            parse_first_funder(&serde_json::json!({}), wallet(), weth()),
            None
        );
    }
}
