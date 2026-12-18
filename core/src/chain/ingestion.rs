use super::ws_provider;
use alloy::providers::Provider;
use alloy::rpc::types::{Filter, Log};
use anyhow::Result;
use futures_util::StreamExt;
use tokio::sync::mpsc;

/// Subscribe to logs for `address` and forward them over `tx`. Reconnects on drop.
///
/// # Known limitations (Phase 1)
///
/// - **Reconnect gap:** `subscribe_logs` (eth_subscribe) is live-only with no
///   backfill. Logs emitted between a dropped stream and re-subscribe are
///   MISSED. Reconnection prevents permanent death, NOT gap loss. Phase 2
///   follow-up (spec §8 backfill): track the last-seen block and issue
///   `eth_getLogs(fromBlock = last_seen + 1)` on reconnect to bridge the gap.
/// - **Fixed 500ms backoff:** constant ~2 attempts/sec during a sustained
///   outage. Phase 2 should use exponential backoff with jitter and a cap.
/// - **Fatal vs transient:** connect/subscribe errors are logged and retried
///   forever; the only `Ok(())` return is receiver-drop. A permanent misconfig
///   (e.g. a malformed WS URL) retries silently rather than surfacing to the
///   supervisor. The `Result` return is effectively "exits only when the
///   consumer is gone."
/// - **No reorg handling:** a log from a reorged-out block is still forwarded
///   (the plan's "reorg-safe" aspiration is deferred).
pub async fn stream_logs(
    ws_url: String,
    address: alloy::primitives::Address,
    tx: mpsc::Sender<Log>,
) -> Result<()> {
    loop {
        match ws_provider(&ws_url).await {
            Ok(provider) => {
                let filter = Filter::new().address(address);
                match provider.subscribe_logs(&filter).await {
                    Ok(sub) => {
                        let mut stream = sub.into_stream();
                        while let Some(log) = stream.next().await {
                            if tx.send(log).await.is_err() {
                                return Ok(());
                            }
                        }
                        tracing::warn!("log stream ended; reconnecting");
                    }
                    Err(e) => tracing::error!(?e, "subscribe_logs failed"),
                }
            }
            Err(e) => tracing::error!(?e, "ws connect failed"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}
