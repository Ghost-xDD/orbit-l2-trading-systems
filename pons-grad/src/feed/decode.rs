use crate::feed::FeedTx;
use alloy::consensus::{Transaction, TxEnvelope};
use alloy::eips::eip2718::Decodable2718;
use alloy::primitives::Bytes;
use anyhow::{anyhow, Context, Result};
use base64::Engine;
use serde::Deserialize;
use std::io::Read;

const MAX_BATCH_DEPTH: u8 = 16;
const MAX_L2_MESSAGE_SIZE: usize = 256 * 1024 * 1024;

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

pub fn parse_feed_frame(text: &str) -> Result<Vec<FeedTx>> {
    let env: FeedEnvelope = serde_json::from_str(text).context("feed JSON")?;
    let mut out = Vec::new();
    for item in env.messages {
        let Some(l2_b64) = item
            .message
            .and_then(|msg| msg.message)
            .and_then(|msg| msg.l2_msg)
        else {
            continue;
        };
        let raw = base64::engine::general_purpose::STANDARD
            .decode(l2_b64.trim())
            .context("l2Msg base64")?;
        match decode_l2_transactions(&raw) {
            Ok(mut txs) => out.append(&mut txs),
            Err(error) => tracing::debug!(?error, "l2 decode failed for feed message"),
        }
    }
    Ok(out)
}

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
                let segment = &payload[pos..pos + len];
                pos += len;
                if let Err(error) = decode_l2_message(segment, depth + 1, out) {
                    tracing::debug!(?error, "skipping bad nested L2 segment");
                }
            }
            Ok(())
        }
        4 => match decode_signed_tx(payload) {
            Ok(tx) => {
                out.push(tx);
                Ok(())
            }
            Err(error) => {
                tracing::debug!(?error, len = payload.len(), "signed tx decode failed");
                Ok(())
            }
        },
        6 => Ok(()),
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
        _ => Ok(()),
    }
}

fn decode_signed_tx(raw: &[u8]) -> Result<FeedTx> {
    let envelope = TxEnvelope::decode_2718(&mut &raw[..]).context("TxEnvelope decode_2718")?;
    let tx_hash = *envelope.tx_hash();
    let from = envelope.recover_signer().context("recover_signer")?;
    let to = envelope.to().into_to();
    let input = Bytes::copy_from_slice(envelope.input());
    let value = envelope.value();
    Ok(FeedTx {
        tx_hash,
        from,
        to,
        input,
        value,
        timestamp: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{Address, B256, U256};

    #[test]
    fn decode_signed_tx_fixture_recovers_sender() {
        let raw = include_bytes!("testdata/signed_tx.bin");
        let tx = decode_signed_tx(raw).expect("decode signed tx fixture");
        assert_eq!(
            format!("{:#x}", tx.from),
            "0x668698b46a4bcd1c7396646c7bd628a6ed864f8d"
        );
        assert_ne!(tx.tx_hash, B256::ZERO);
        assert!(!tx.input.is_empty());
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
        assert!(
            txs.iter().any(|tx| tx.value > U256::ZERO),
            "expected at least one tx with non-zero value"
        );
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
