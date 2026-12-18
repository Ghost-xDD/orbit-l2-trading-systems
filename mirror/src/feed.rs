use crate::blocks::{FrameSource, RpcBlock};
use crate::recover::RecoveredTx;
use base64::Engine;
use serde::Deserialize;
use std::collections::HashSet;
use std::io::Read;

const MAX_BATCH_DEPTH: u8 = 16;
const MAX_L2_MESSAGE_SIZE: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedFrame {
    pub sequence: u64,
    pub timestamp: u64,
    pub block_number: Option<u64>,
    pub payloads: Vec<Vec<u8>>,
    /// Who delivered this block. Feed frames carry raw `payloads` and pay for
    /// ECDSA; RPC blocks arrive with senders resolved in `recovered`.
    pub source: FrameSource,
    pub recovered: Option<Vec<RecoveredTx>>,
    /// Unix ns this process received the envelope. None for parser/RPC frames.
    pub arrival_unix_ns: Option<u64>,
    pub first_byte_unix_ns: Option<u64>,
    pub reader: Option<&'static str>,
    pub socket_id: Option<u8>,
}

impl FeedFrame {
    /// An exec-RPC block as a frame: same sequence space (sequence == block
    /// number on this chain), no payloads to recover.
    pub fn from_rpc_block(block: RpcBlock) -> Self {
        Self {
            sequence: block.number,
            timestamp: block.timestamp,
            block_number: Some(block.number),
            payloads: Vec::new(),
            source: FrameSource::Rpc,
            recovered: Some(block.txs),
            arrival_unix_ns: None,
            first_byte_unix_ns: None,
            reader: None,
            socket_id: None,
        }
    }

    /// Transactions in the frame, before any recovery cost is paid.
    pub fn tx_count(&self) -> usize {
        match &self.recovered {
            Some(r) => r.len(),
            None => self.payloads.len(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct FeedEnvelope {
    #[serde(default)]
    messages: Vec<FeedItem>,
}

#[derive(Debug, Deserialize)]
struct FeedItem {
    #[serde(rename = "sequenceNumber")]
    sequence_number: Option<u64>,
    message: Option<FeedMessageWrap>,
}

#[derive(Debug, Deserialize)]
struct FeedMessageWrap {
    message: Option<L1IncomingMessage>,
}

#[derive(Debug, Deserialize)]
struct L1IncomingMessage {
    header: Option<L1Header>,
    #[serde(rename = "l2Msg", alias = "l2msg")]
    l2_msg: Option<serde_json::Value>,
    #[serde(rename = "l2MsgBase64", default)]
    l2_msg_base64: Option<String>,
}

fn l2_b64(inner: &L1IncomingMessage) -> Option<&str> {
    match &inner.l2_msg {
        Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s.as_str()),
        _ => inner.l2_msg_base64.as_deref().filter(|s| !s.is_empty()),
    }
}

#[derive(Debug, Deserialize)]
struct L1Header {
    timestamp: Option<u64>,
}

pub fn parse_feed_frame(text: &str) -> Vec<FeedFrame> {
    let Ok(env) = serde_json::from_str::<FeedEnvelope>(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in env.messages {
        let Some(sequence) = item.sequence_number else {
            continue;
        };
        if seen.contains(&sequence) {
            continue;
        }
        let Some(inner) = item.message.and_then(|w| w.message) else {
            continue;
        };
        let timestamp = inner.header.as_ref().and_then(|h| h.timestamp).unwrap_or(0);
        let Some(l2_b64) = l2_b64(&inner) else {
            continue;
        };
        let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(l2_b64.trim()) else {
            continue;
        };
        let payloads = collect_signed_payloads(&raw);
        if !seen.insert(sequence) {
            continue;
        }
        out.push(FeedFrame {
            sequence,
            timestamp,
            block_number: Some(sequence),
            payloads,
            source: FrameSource::Feed,
            recovered: None,
            arrival_unix_ns: None,
            first_byte_unix_ns: None,
            reader: None,
            socket_id: None,
        });
    }
    out
}

pub fn collect_signed_payloads(data: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    walk_capped(data, 0, MAX_L2_MESSAGE_SIZE, &mut out);
    out
}

fn brotli_decompress_capped(payload: &[u8], max: usize) -> Option<Vec<u8>> {
    let mut decoder = brotli::Decompressor::new(payload, 4096);
    let mut decompressed = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = match decoder.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return None,
        };
        if decompressed.len() + n > max {
            return None;
        }
        decompressed.extend_from_slice(&buf[..n]);
    }
    Some(decompressed)
}

fn walk_capped(data: &[u8], depth: u8, max_l2: usize, out: &mut Vec<Vec<u8>>) {
    if data.is_empty() {
        return;
    }
    let kind = data[0];
    let payload = &data[1..];
    match kind {
        3 => {
            if depth >= MAX_BATCH_DEPTH {
                return;
            }
            let mut pos = 0usize;
            while pos < payload.len() {
                if pos + 8 > payload.len() {
                    break;
                }
                let len = u64::from_be_bytes(payload[pos..pos + 8].try_into().unwrap()) as usize;
                pos += 8;
                if len == 0 || len > max_l2 || pos + len > payload.len() {
                    break;
                }
                let segment = &payload[pos..pos + len];
                pos += len;
                walk_capped(segment, depth + 1, max_l2, out);
            }
        }
        4 => {
            if !payload.is_empty() {
                out.push(payload.to_vec());
            }
        }
        6 => {}
        9 => {
            let Some(decompressed) = brotli_decompress_capped(payload, max_l2) else {
                return;
            };
            walk_capped(&decompressed, depth.saturating_add(1), max_l2, out);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn signed_tx_kind4_yields_one_payload_equal_to_the_fixture() {
        let raw = include_bytes!("../testdata/signed_tx.bin");
        let mut wrapped = Vec::with_capacity(1 + raw.len());
        wrapped.push(4u8);
        wrapped.extend_from_slice(raw);
        let payloads = collect_signed_payloads(&wrapped);
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0], raw);
    }

    #[test]
    fn l2_batch_kind3_extracts_many_payloads_in_order() {
        let raw = include_bytes!("../testdata/l2_batch.bin");
        assert_eq!(raw[0], 3);
        let payloads = collect_signed_payloads(raw);
        assert!(payloads.len() >= 10, "got {}", payloads.len());
        let signed = include_bytes!("../testdata/signed_tx.bin");
        assert_eq!(payloads[0], signed.as_slice());
    }

    #[test]
    fn kind_6_and_unknown_are_skipped() {
        assert!(collect_signed_payloads(b"\x06\x01\x02\x03").is_empty());
        assert!(collect_signed_payloads(b"\x01\xff").is_empty());
        assert!(collect_signed_payloads(b"").is_empty());
    }

    #[test]
    fn kind_9_brotli_recurses_to_signed_tx() {
        let inner = {
            let raw = include_bytes!("../testdata/signed_tx.bin");
            let mut v = Vec::with_capacity(1 + raw.len());
            v.push(4u8);
            v.extend_from_slice(raw);
            v
        };
        let mut encoded = Vec::new();
        let mut enc = brotli::CompressorWriter::new(&mut encoded, 4096, 5, 22);
        enc.write_all(&inner).unwrap();
        enc.flush().unwrap();
        drop(enc);
        let mut wrapped = Vec::with_capacity(1 + encoded.len());
        wrapped.push(9u8);
        wrapped.extend_from_slice(&encoded);
        let payloads = collect_signed_payloads(&wrapped);
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0], include_bytes!("../testdata/signed_tx.bin"));
    }

    #[test]
    fn nested_kind_3_keeps_order_and_skips_kind_6() {
        let signed = include_bytes!("../testdata/signed_tx.bin");
        let mut first = Vec::with_capacity(1 + signed.len());
        first.push(4u8);
        first.extend_from_slice(signed);
        let skip = b"\x06".as_slice();
        let mut nested = Vec::new();
        nested.push(3u8);
        nested.extend_from_slice(&(first.len() as u64).to_be_bytes());
        nested.extend_from_slice(&first);
        nested.extend_from_slice(&(skip.len() as u64).to_be_bytes());
        nested.extend_from_slice(skip);
        nested.extend_from_slice(&(first.len() as u64).to_be_bytes());
        nested.extend_from_slice(&first);
        let payloads = collect_signed_payloads(&nested);
        assert_eq!(payloads.len(), 2);
        assert_eq!(payloads[0], signed);
        assert_eq!(payloads[1], signed);
    }

    #[test]
    fn empty_messages_yield_no_frames() {
        assert!(parse_feed_frame(r#"{"version":1,"messages":[]}"#).is_empty());
    }

    #[test]
    fn envelope_uses_sequence_as_block_not_l1_header() {
        let text = include_str!("../testdata/envelope_docs.json");
        let frames = parse_feed_frame(text);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].sequence, 25_757_171);
        assert_eq!(frames[0].timestamp, 1_671_691_403);
        assert_eq!(frames[0].block_number, Some(25_757_171));
        assert_ne!(frames[0].block_number, Some(16_238_523));
    }

    #[test]
    fn parse_feed_frame_block_number_is_sequence() {
        let frames = parse_feed_frame(include_str!("../testdata/envelope_signed_tx.json"));
        assert_eq!(frames[0].sequence, 48_462_964);
        assert_eq!(frames[0].block_number, Some(48_462_964));
        assert_ne!(frames[0].block_number, Some(123456));
    }

    #[test]
    fn direct_l2msg_object_uses_l2msgbase64() {
        let official = include_str!("../testdata/envelope_signed_tx.json");
        let env: serde_json::Value = serde_json::from_str(official).unwrap();
        let b64 = env["messages"][0]["message"]["message"]["l2Msg"]
            .as_str()
            .unwrap()
            .to_string();
        let mut direct = env.clone();
        direct["messages"][0]["message"]["message"]["l2Msg"] = serde_json::json!({
            "kind": 3,
            "kindName": "Batch"
        });
        direct["messages"][0]["message"]["message"]["l2MsgBase64"] = serde_json::Value::String(b64);
        let frames = parse_feed_frame(&direct.to_string());
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].sequence, 48_462_964);
        assert_eq!(
            frames[0].payloads[0],
            include_bytes!("../testdata/signed_tx.bin")
        );
    }

    #[test]
    fn direct_object_without_base64_yields_no_frame() {
        let official = include_str!("../testdata/envelope_signed_tx.json");
        let env: serde_json::Value = serde_json::from_str(official).unwrap();
        let mut direct = env;
        direct["messages"][0]["message"]["message"]["l2Msg"] = serde_json::json!({"kind": 3});
        let frames = parse_feed_frame(&direct.to_string());
        assert!(frames.is_empty());
    }

    #[test]
    fn envelope_signed_tx_wraps_kind4() {
        let text = include_str!("../testdata/envelope_signed_tx.json");
        let frames = parse_feed_frame(text);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].sequence, 48_462_964);
        assert_eq!(frames[0].timestamp, 1_787_936_689);
        assert_eq!(frames[0].payloads.len(), 1);
        assert_eq!(
            frames[0].payloads[0],
            include_bytes!("../testdata/signed_tx.bin")
        );
    }

    #[test]
    fn duplicate_sequence_in_one_frame_emits_once() {
        let text = include_str!("../testdata/envelope_signed_tx.json");
        let env: serde_json::Value = serde_json::from_str(text).unwrap();
        let mut dup = env.clone();
        let msgs = dup["messages"].as_array().unwrap().clone();
        dup["messages"] = serde_json::Value::Array(vec![msgs[0].clone(), msgs[0].clone()]);
        let frames = parse_feed_frame(&dup.to_string());
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payloads.len(), 1);
    }

    #[test]
    fn invalid_first_duplicate_sequence_then_valid_emits_once() {
        let text = include_str!("../testdata/envelope_signed_tx.json");
        let env: serde_json::Value = serde_json::from_str(text).unwrap();
        let mut invalid_first = env.clone();
        let mut bad = invalid_first["messages"][0].clone();
        bad.as_object_mut()
            .unwrap()
            .get_mut("message")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .get_mut("message")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("l2Msg");
        let good = env["messages"][0].clone();
        invalid_first["messages"] = serde_json::Value::Array(vec![bad, good]);
        let frames = parse_feed_frame(&invalid_first.to_string());
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].sequence, 48_462_964);
        assert_eq!(frames[0].payloads.len(), 1);
        assert_eq!(
            frames[0].payloads[0],
            include_bytes!("../testdata/signed_tx.bin")
        );
    }

    #[test]
    fn brotli_decompress_capped_rejects_oversized_output() {
        let mut inner = vec![0u8; 64];
        inner[0] = 4;
        inner[1..].fill(0xab);
        let mut encoded = Vec::new();
        let mut enc = brotli::CompressorWriter::new(&mut encoded, 4096, 5, 22);
        enc.write_all(&inner).unwrap();
        enc.flush().unwrap();
        drop(enc);
        assert!(brotli_decompress_capped(&encoded, 16).is_none());
        let decompressed = brotli_decompress_capped(&encoded, 128).unwrap();
        assert_eq!(decompressed.len(), inner.len());
    }

    #[test]
    fn kind_9_over_decompress_cap_yields_no_payloads() {
        let mut inner = vec![0u8; 64];
        inner[0] = 4;
        inner[1..].fill(0xcd);
        let mut encoded = Vec::new();
        let mut enc = brotli::CompressorWriter::new(&mut encoded, 4096, 5, 22);
        enc.write_all(&inner).unwrap();
        enc.flush().unwrap();
        drop(enc);
        let mut wrapped = Vec::with_capacity(1 + encoded.len());
        wrapped.push(9u8);
        wrapped.extend_from_slice(&encoded);
        let mut out = Vec::new();
        walk_capped(&wrapped, 0, 16, &mut out);
        assert!(out.is_empty());
    }
}
