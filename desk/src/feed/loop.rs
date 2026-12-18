use crate::feed::parse_feed_frame;
use crate::feed::FeedTx;
use crate::runtime::RuntimeState;
use alloy::primitives::Address;
use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::{connect_async, tungstenite::Message};

const STABLE_SESSION: Duration = Duration::from_secs(30);

fn reconnect_delay(attempt: u32) -> Duration {
    let secs = 1u64.checked_shl(attempt).unwrap_or(u64::MAX).min(30);
    Duration::from_secs(secs)
}

fn connect_feed_error(_cause: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("connect sequencer feed")
}

fn opaque_feed_error(kind: &'static str, _cause: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{kind}")
}

fn should_reset_backoff(session_duration: Duration) -> bool {
    session_duration >= STABLE_SESSION
}

enum FeedLoopExit {
    ChannelClosed,
}

async fn run_feed_once(
    ws_url: &str,
    filter: &Arc<dyn Fn(Address, Option<Address>) -> bool + Send + Sync>,
    tx: &mpsc::Sender<FeedTx>,
    health: &RuntimeState,
) -> (Result<FeedLoopExit>, Duration) {
    if ws_url.trim().is_empty() {
        return (Err(anyhow!("SEQUENCER_FEED_WS empty")), Duration::ZERO);
    }

    let (ws, _) = match connect_async(ws_url).await {
        Ok(conn) => conn,
        Err(error) => {
            return (Err(connect_feed_error(error)), Duration::ZERO);
        }
    };
    let connected_at = std::time::Instant::now();
    health.set_feed_healthy(true);
    let (mut sink, mut stream) = ws.split();
    tracing::info!("sequencer feed connected");

    let mut ping = tokio::time::interval(Duration::from_secs(20));
    ping.tick().await;

    loop {
        tokio::select! {
            _ = ping.tick() => {
                if sink.send(Message::Ping(vec![].into())).await.is_err() {
                    return (
                        Err(anyhow!("feed ping failed")),
                        connected_at.elapsed(),
                    );
                }
            }
            msg = stream.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let txs = match parse_feed_frame(text.as_ref()) {
                            Ok(txs) => txs,
                            Err(error) => {
                                tracing::debug!(?error, "feed frame parse error");
                                continue;
                            }
                        };
                        for feed_tx in txs {
                            if !(filter)(feed_tx.from, feed_tx.to) {
                                continue;
                            }
                            if tx.send(feed_tx).await.is_err() {
                                return (
                                    Ok(FeedLoopExit::ChannelClosed),
                                    connected_at.elapsed(),
                                );
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = sink.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Frame(_))) => {}
                    Some(Ok(Message::Binary(_))) => {}
                    Some(Ok(Message::Close(_))) | None => {
                        return (
                            Err(anyhow!("sequencer feed closed")),
                            connected_at.elapsed(),
                        );
                    }
                    Some(Err(error)) => {
                        return (
                            Err(opaque_feed_error("sequencer feed ws error", error)),
                            connected_at.elapsed(),
                        );
                    }
                }
            }
        }
    }
}

pub async fn run_feed_forever(
    ws_url: String,
    filter: Arc<dyn Fn(Address, Option<Address>) -> bool + Send + Sync>,
    tx: mpsc::Sender<FeedTx>,
    health: RuntimeState,
) {
    let mut failures = 0u32;
    loop {
        let (outcome, session_duration) = run_feed_once(&ws_url, &filter, &tx, &health).await;
        match outcome {
            Ok(FeedLoopExit::ChannelClosed) => {
                health.set_feed_healthy(false);
                return;
            }
            Err(_) => {
                health.set_feed_healthy(false);
                if should_reset_backoff(session_duration) {
                    failures = 0;
                }
                let delay = reconnect_delay(failures);
                failures = failures.saturating_add(1);
                tracing::warn!(
                    delay_secs = delay.as_secs(),
                    session_secs = session_duration.as_secs(),
                    "sequencer feed disconnected"
                );
                tokio::time::sleep(delay).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_delay_grows_and_caps() {
        assert_eq!(reconnect_delay(0), Duration::from_secs(1));
        assert_eq!(reconnect_delay(1), Duration::from_secs(2));
        assert_eq!(reconnect_delay(5), Duration::from_secs(30));
        assert_eq!(reconnect_delay(99), Duration::from_secs(30));
    }

    #[test]
    fn backoff_resets_only_after_stable_session() {
        assert!(!should_reset_backoff(Duration::ZERO));
        assert!(!should_reset_backoff(Duration::from_secs(29)));
        assert!(should_reset_backoff(Duration::from_secs(30)));
        assert!(should_reset_backoff(Duration::from_secs(120)));
    }

    #[test]
    fn connect_feed_error_omits_ws_url_and_key() {
        let url = "wss://eth-mainnet.g.alchemy.com/v2/SECRET_KEY_abc123";
        let err = connect_feed_error(anyhow!("tls handshake failed for {url}"));
        let shown = format!("{err:?}");
        assert!(
            !shown.contains("SECRET_KEY"),
            "connect error leaked key: {shown}"
        );
        assert!(!shown.contains(url), "connect error leaked ws url: {shown}");
        assert!(
            !shown.contains("alchemy.com"),
            "connect error leaked host: {shown}"
        );
    }

    #[test]
    fn opaque_feed_error_omits_ws_url_and_key() {
        let url = "wss://eth-mainnet.g.alchemy.com/v2/SECRET_KEY_abc123";
        let err = opaque_feed_error("sequencer feed ws error", format!("io error at {url}"));
        let shown = format!("{err:?}");
        assert!(
            !shown.contains("SECRET_KEY"),
            "ws error leaked key: {shown}"
        );
        assert!(!shown.contains(url), "ws error leaked ws url: {shown}");
    }
}
