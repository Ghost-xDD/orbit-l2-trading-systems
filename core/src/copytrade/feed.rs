//! Robinhood / Nitro sequencer feed reader.
//!
//! Connects to `SEQUENCER_FEED_WS`, decodes Nitro `BroadcastMessage` frames,
//! walks L2 message kinds (batch / signed tx / brotli), and emits roster-
//! matched user txs. Used as the primary copytrade detection trigger; Alchemy
//! Transfer logs remain the fallback via [`super::watcher`]'s `TxDedup`.

use alloy::consensus::TxEnvelope;
use alloy::eips::eip2718::Decodable2718;
use alloy::primitives::{Address, Bytes, B256};
use anyhow::{anyhow, Context, Result};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::collections::HashSet;
use std::io::Read;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::{connect_async, tungstenite::Message};

/// Max nested batch depth — matches Nitro `parseL2Message`.
const MAX_BATCH_DEPTH: u8 = 16;
/// Nitro `MaxL2MessageSize` is far larger; keep a sane client-side ceiling.
const MAX_L2_MESSAGE_SIZE: usize = 256 * 1024 * 1024;

/// One signed user transaction decoded from the sequencer feed.
#[derive(Debug, Clone)]
pub struct FeedTx {
    pub tx_hash: B256,
    pub from: Address,
    pub to: Option<Address>,
    pub input: Bytes,
}

/// JSON envelope published by Nitro's feed (BroadcastMessage / FeedMessage).
#[derive(Debug, Deserialize)]
struct FeedEnvelope {
    #[serde(default)]
    messages: Vec<FeedItem>,
}

#[derive(Debug, Deserialize)]
struct FeedItem {
    message: Option<FeedMessageWrap>,
}

#[derive(Debug, Deserialize)]
struct FeedMessageWrap {
    message: Option<L1IncomingMessage>,
}

#[derive(Debug, Deserialize)]
struct L1IncomingMessage {
    #[serde(rename = "l2Msg", alias = "l2msg")]
    l2_msg: Option<String>,
}

/// Decode every signed user tx contained in a raw L2 message blob
/// (`kind` byte + payload, Nitro `ParseL2Transactions` shape).
pub fn decode_l2_transactions(data: &[u8]) -> Result<Vec<FeedTx>> {
    let mut out = Vec::new();
    decode_l2_message(data, 0, &mut out)?;
    Ok(out)
}

fn decode_l2_message(data: &[u8], depth: u8, out: &mut Vec<FeedTx>) -> Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    let kind = data[0];
    let payload = &data[1..];
    match kind {
        // Batch — nested length-prefixed (8-byte big-endian) L2 messages.
        3 => {
            if depth >= MAX_BATCH_DEPTH {
                return Err(anyhow!("L2 batch depth exceeded"));
            }
            let mut pos = 0usize;
            while pos < payload.len() {
                if pos + 8 > payload.len() {
                    break;
                }
                let len = u64::from_be_bytes(payload[pos..pos + 8].try_into().unwrap()) as usize;
                pos += 8;
                if len == 0 || len > MAX_L2_MESSAGE_SIZE || pos + len > payload.len() {
                    break;
                }
                let seg = &payload[pos..pos + len];
                pos += len;
                if let Err(e) = decode_l2_message(seg, depth + 1, out) {
                    tracing::debug!(?e, "skipping bad nested L2 segment");
                }
            }
            Ok(())
        }
        // SignedTx — remaining bytes are an EIP-2718 / legacy envelope.
        4 => match decode_signed_tx(payload) {
            Ok(tx) => {
                out.push(tx);
                Ok(())
            }
            Err(e) => {
                tracing::debug!(?e, len = payload.len(), "signed tx decode failed");
                Ok(())
            }
        }
        // Heartbeat — ignore.
        6 => Ok(()),
        // BrotliCompressed — only valid at top level in Nitro; we accept any depth.
        9 => {
            let mut decoder = brotli::Decompressor::new(payload, 4096);
            let mut decompressed = Vec::new();
            decoder
                .read_to_end(&mut decompressed)
                .context("brotli decompress L2 message")?;
            if decompressed.len() > MAX_L2_MESSAGE_SIZE {
                return Err(anyhow!("brotli L2 message too large"));
            }
            decode_l2_message(&decompressed, depth.saturating_add(1), out)
        }
        // Unsigned / contract / compressed / reserved — ignore for roster filter.
        _ => Ok(()),
    }
}

fn decode_signed_tx(raw: &[u8]) -> Result<FeedTx> {
    use alloy::consensus::Transaction;
    let envelope = TxEnvelope::decode_2718(&mut &raw[..]).context("TxEnvelope decode_2718")?;
    let tx_hash = *envelope.tx_hash();
    let from = envelope.recover_signer().context("recover_signer")?;
    let to = envelope.to().into_to();
    let input = Bytes::copy_from_slice(envelope.input());
    Ok(FeedTx {
        tx_hash,
        from,
        to,
        input,
    })
}

/// Parse one websocket text frame into zero or more signed txs.
pub fn parse_feed_frame(text: &str) -> Result<Vec<FeedTx>> {
    let env: FeedEnvelope = serde_json::from_str(text).context("feed JSON")?;
    let mut out = Vec::new();
    for item in env.messages {
        let Some(l2_b64) = item
            .message
            .and_then(|m| m.message)
            .and_then(|m| m.l2_msg)
        else {
            continue;
        };
        let raw = base64::engine::general_purpose::STANDARD
            .decode(l2_b64.trim())
            .context("l2Msg base64")?;
        match decode_l2_transactions(&raw) {
            Ok(mut txs) => out.append(&mut txs),
            Err(e) => tracing::debug!(?e, "l2 decode failed for feed message"),
        }
    }
    Ok(out)
}

/// Run the feed forever (until the socket dies), pushing roster-matched txs
/// onto `tx`. Caller reconnects on channel close / task exit.
pub async fn run_feed(
    ws_url: &str,
    roster: HashSet<Address>,
    tx: mpsc::Sender<FeedTx>,
) -> Result<()> {
    if ws_url.trim().is_empty() {
        return Err(anyhow!("SEQUENCER_FEED_WS empty"));
    }
    if roster.is_empty() {
        // Still connect so heartbeats keep the supervisor alive; emit nothing.
        tracing::info!("sequencer feed: roster empty; connecting for keepalive only");
    }

    let (ws, _) = connect_async(ws_url)
        .await
        .with_context(|| format!("connect sequencer feed {ws_url}"))?;
    let (mut sink, mut stream) = ws.split();
    tracing::info!(%ws_url, roster = roster.len(), "sequencer feed connected");

    let mut ping = tokio::time::interval(Duration::from_secs(20));
    ping.tick().await;

    loop {
        tokio::select! {
            _ = ping.tick() => {
                if sink.send(Message::Ping(vec![])).await.is_err() {
                    return Err(anyhow!("feed ping failed"));
                }
            }
            msg = stream.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let txs = match parse_feed_frame(&text) {
                            Ok(t) => t,
                            Err(e) => {
                                tracing::debug!(?e, "feed frame parse error");
                                continue;
                            }
                        };
                        for ft in txs {
                            if !roster.is_empty() && !roster.contains(&ft.from) {
                                continue;
                            }
                            if tx.send(ft).await.is_err() {
                                return Ok(());
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        let _ = sink.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Frame(_))) => {}
                    Some(Ok(Message::Binary(_))) => {}
                    Some(Ok(Message::Close(_))) | None => {
                        return Err(anyhow!("sequencer feed closed"));
                    }
                    Some(Err(e)) => {
                        return Err(anyhow!("sequencer feed ws error: {e}"));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_signed_tx_fixture_recovers_sender() {
        let raw = include_bytes!("testdata/signed_tx.bin");
        let tx = decode_signed_tx(raw).expect("decode signed tx fixture");
        assert_eq!(
            format!("{:#x}", tx.from),
            "0x668698b46a4bcd1c7396646c7bd628a6ed864f8d"
        );
        assert_ne!(tx.tx_hash, B256::ZERO);
    }

    #[test]
    fn decode_batch_fixture_extracts_signed_txs() {
        let raw = include_bytes!("testdata/l2_batch.bin");
        assert_eq!(raw[0], 3, "fixture should be an L2 batch");
        let txs = decode_l2_transactions(raw).expect("decode batch");
        assert!(
            txs.len() >= 10,
            "expected many signed txs in captured batch, got {}",
            txs.len()
        );
        // Every recovered tx must have a non-zero hash and from.
        for tx in &txs {
            assert_ne!(tx.tx_hash, B256::ZERO);
            assert_ne!(tx.from, Address::ZERO);
        }
    }

    #[test]
    fn parse_feed_frame_empty_messages() {
        let txs = parse_feed_frame(r#"{"version":1,"messages":[]}"#).unwrap();
        assert!(txs.is_empty());
    }
}
