use alloy::primitives::{Address, U256};
use base64::Engine;
use mirror::reconcile::parse_eth_call_u256;
use mirror::types::is_funding_asset;

use crate::page::Bag;
use crate::score::QUIET_BLOCKS;

/// Six hours at the measured pace of about 10 blocks per second.
pub const WINDOW_BLOCKS: u64 = 6 * 3_600 * 10;

/// A buy spends native ETH, WETH, or USDG. The measured wallet spent USDG.
/// META and NVDA are the pool token, not the asset anyone spends.
pub fn spend_asset(token: &[u8; 20]) -> bool {
    is_funding_asset(Address::from(*token))
}

pub fn in_scoring_window(block: u64, head: u64) -> bool {
    head.saturating_sub(block) <= WINDOW_BLOCKS
}

pub fn wait_blocks(last_activity: u64, head: u64) -> u64 {
    QUIET_BLOCKS.saturating_sub(head.saturating_sub(last_activity))
}

/// Pool ids are 32-byte values. A Direct frame is signed txs, not Swap logs,
/// so a known id inside a payload is a print on that pool.
pub fn pool_ids_in_payload(payload: &[u8], ids: &[[u8; 32]]) -> Vec<[u8; 32]> {
    ids.iter().copied().filter(|id| contains(payload, id)).collect()
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// One buy-then-sell `eth_call`. A revert, a null result, or dust sends nothing.
pub fn call_passes(body: &str, dust: u128) -> bool {
    match parse_eth_call_u256(body) {
        Some(amount) => amount > U256::from(dust),
        None => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SellStep {
    Hold,
    Wait,
    Submit,
}

/// Submit on the block before `sell_at` so the sell can land on buy+5.
/// A follow does not move `sell_at`. A miss keeps submitting until flat.
pub fn sell_step(bag: &Bag, head: u64) -> SellStep {
    match bag {
        Bag::Open { sell_at, .. } if head + 1 >= *sell_at => SellStep::Submit,
        Bag::Open { .. } => SellStep::Wait,
        Bag::Retrying { .. } => SellStep::Submit,
        Bag::Flat | Bag::Checking { .. } => SellStep::Hold,
    }
}

pub fn spend_quotes() -> Vec<[u8; 20]> {
    vec![
        <[u8; 20]>::from(mirror::types::USDG),
        <[u8; 20]>::from(mirror::types::WETH),
        [0u8; 20],
    ]
}

/// Initialize for these pool ids only. The id is topic1, so this is an index
/// lookup from genesis, not a scan of every pool ever created.
pub fn init_query(ids: &[[u8; 32]]) -> String {
    let topic = hex32(&crate::decode::initialize_topic());
    let ors = ids.iter().map(|id| format!("\"0x{}\"", hex32(id))).collect::<Vec<_>>().join(",");
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"eth_getLogs","params":[{{"fromBlock":"0x0","toBlock":"latest","address":"0x8366a39cc670b4001a1121b8f6a443a643e40951","topics":["0x{topic}",[{ors}]]}}]}}"#
    )
}

pub fn pool_ids(rows: &[WarmRow]) -> Vec<[u8; 32]> {
    let swap = crate::decode::swap_topic();
    let mut ids = Vec::new();
    for row in rows {
        if row.log.topics.first() == Some(&swap) {
            if let Some(id) = row.log.topics.get(1) {
                if !ids.contains(id) {
                    ids.push(*id);
                }
            }
        }
    }
    ids
}

/// Batched lookup of only the swap hashes we kept. A full block would pull every other tx.
pub fn txs_query(hashes: &[[u8; 32]]) -> String {
    let calls = hashes
        .iter()
        .enumerate()
        .map(|(i, hash)| {
            format!(
                r#"{{"jsonrpc":"2.0","id":{i},"method":"eth_getTransactionByHash","params":["0x{}"]}}"#,
                hex32(hash)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("[{calls}]")
}

pub fn senders_in_txs(body: &str) -> std::collections::HashMap<[u8; 32], String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return std::collections::HashMap::new();
    };
    let mut out = std::collections::HashMap::new();
    let items = v.as_array().cloned().unwrap_or_else(|| vec![v]);
    for item in items {
        let Some(tx) = item.get("result") else {
            continue;
        };
        let Some(hash) = tx.get("hash").and_then(|h| h.as_str()).and_then(hex_fixed::<32>) else {
            continue;
        };
        let Some(from) = tx.get("from").and_then(|f| f.as_str()) else {
            continue;
        };
        out.insert(hash, from.to_string());
    }
    out
}

fn hex32(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub struct TapeMark {
    pub head: u64,
    pub pools: Vec<[u8; 32]>,
}

pub struct WarmJob {
    pub from: u64,
    pub to: u64,
    /// False means the saved cursor is inside the window: fetch only `(cursor, head]`.
    /// The gap stays unfiltered so a pool's first print is still visible.
    pub cold: bool,
}

/// A saved cursor inside the window only fills the gap. A missing or stale
/// cursor pays for the window once. The fire path does not call this.
pub fn warm_job(mark: Option<&TapeMark>, head: u64) -> WarmJob {
    match mark {
        Some(mark) if mark.head > head => WarmJob {
            from: head.saturating_add(1),
            to: head,
            cold: false,
        },
        Some(mark) if mark.head > 0 && head - mark.head <= WINDOW_BLOCKS => WarmJob {
            from: mark.head.saturating_add(1),
            to: head,
            cold: false,
        },
        _ => WarmJob {
            from: head.saturating_sub(WINDOW_BLOCKS),
            to: head,
            cold: true,
        },
    }
}

pub fn swap_log_query_pools(from_block: u64, to_block: u64, ids: &[[u8; 32]]) -> String {
    let topic = hex32(&crate::decode::swap_topic());
    let ors = ids
        .iter()
        .map(|id| format!("\"0x{}\"", hex32(id)))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"eth_getLogs","params":[{{"fromBlock":"0x{from_block:x}","toBlock":"0x{to_block:x}","address":"0x8366a39cc670b4001a1121b8f6a443a643e40951","topics":["0x{topic}",[{ors}]]}}]}}"#
    )
}

/// One event per graduated Pons pool, emitted by the hook. Not a PoolManager scan.
pub fn registered_query(from_block: u64, to_block: u64) -> String {
    let topic = hex32(&crate::decode::pool_registered_topic());
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"eth_getLogs","params":[{{"fromBlock":"0x{from_block:x}","toBlock":"0x{to_block:x}","address":"0xe5e702641ea86f4ae6cc3cdaed2b886f976be044","topics":["0x{topic}"]}}]}}"#
    )
}

pub fn registered_ids(body: &str) -> Vec<[u8; 32]> {
    let mut ids = Vec::new();
    for row in warm_rows(body) {
        if let Some(id) = crate::decode::read_pool_registered(&row.log) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

pub fn weth_price_query(from_block: u64, to_block: u64) -> String {
    let topic = hex32(&crate::money::v3_swap_topic());
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"eth_getLogs","params":[{{"fromBlock":"0x{from_block:x}","toBlock":"0x{to_block:x}","address":"0x52e65b17fb6e5ba00ed806f37afcd2daa50271ca","topics":["0x{topic}"]}}]}}"#
    )
}

pub fn modify_query(ids: &[[u8; 32]]) -> String {
    let topic = hex32(&crate::money::modify_liquidity_topic());
    let ors = ids.iter().map(|id| format!("\"0x{}\"", hex32(id))).collect::<Vec<_>>().join(",");
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"eth_getLogs","params":[{{"fromBlock":"0x0","toBlock":"latest","address":"0x8366a39cc670b4001a1121b8f6a443a643e40951","topics":["0x{topic}",[{ors}]]}}]}}"#
    )
}

pub fn swap_log_query(from_block: u64, to_block: u64) -> String {
    let topic = crate::decode::swap_topic();
    let topic = topic.iter().map(|b| format!("{b:02x}")).collect::<String>();
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"eth_getLogs","params":[{{"fromBlock":"0x{from_block:x}","toBlock":"0x{to_block:x}","address":"0x8366a39cc670b4001a1121b8f6a443a643e40951","topics":["0x{topic}"]}}]}}"#
    )
}

pub fn tx_sender(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    Some(v.get("result")?.get("from")?.as_str()?.to_string())
}

pub fn direct_frame(block: u64, signed_tx: &[u8]) -> String {
    let mut raw = Vec::with_capacity(1 + signed_tx.len());
    raw.push(4);
    raw.extend_from_slice(signed_tx);
    let b64 = base64::engine::general_purpose::STANDARD.encode(raw);
    format!(
        r#"{{"version":1,"messages":[{{"sequenceNumber":{block},"message":{{"message":{{"header":{{"timestamp":1}},"l2Msg":"{b64}"}}}}}}]}}"#
    )
}

pub struct WarmRow {
    pub block: u64,
    pub tx: [u8; 32],
    pub log: crate::decode::Log,
}

/// Logs from `eth_getLogs`. The trader is not in the log; the caller joins the tx sender.
pub fn warm_rows(body: &str) -> Vec<WarmRow> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let Some(rows) = v.get("result").and_then(|r| r.as_array()) else {
        return Vec::new();
    };
    rows.iter().filter_map(warm_row).collect()
}

fn warm_row(v: &serde_json::Value) -> Option<WarmRow> {
    let address = hex_fixed::<20>(v.get("address")?.as_str()?)?;
    let topics = v
        .get("topics")?
        .as_array()?
        .iter()
        .filter_map(|t| t.as_str().and_then(hex_fixed::<32>))
        .collect();
    let data = hex_bytes(v.get("data")?.as_str()?)?;
    let block = hex_u64(v.get("blockNumber")?.as_str()?)?;
    let tx = hex_fixed::<32>(v.get("transactionHash")?.as_str()?)?;
    Some(WarmRow {
        block,
        tx,
        log: crate::decode::Log {
            address,
            topics,
            data,
        },
    })
}

fn hex_u64(s: &str) -> Option<u64> {
    let s = s.strip_prefix("0x").unwrap_or(s);
    u64::from_str_radix(s, 16).ok()
}

fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    let s = s.strip_prefix("0x").unwrap_or(s);
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

fn hex_fixed<const N: usize>(s: &str) -> Option<[u8; N]> {
    let bytes = hex_bytes(s)?;
    if bytes.len() != N {
        return None;
    }
    let mut out = [0u8; N];
    out.copy_from_slice(&bytes);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(hex: &[u8]) -> [u8; 20] {
        let mut out = [0u8; 20];
        for i in 0..20 {
            out[i] = (nibble(hex[i * 2]) << 4) | nibble(hex[i * 2 + 1]);
        }
        out
    }

    fn nibble(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => 0,
        }
    }

    #[test]
    fn log_query_is_the_pool_manager_and_a_sender_comes_from_the_tx() {
        let q = swap_log_query(10, 20);
        assert!(q.contains("eth_getLogs"));
        assert!(registered_query(0, 10).contains("e5e702641ea86f4ae6cc3cdaed2b886f976be044"));
        assert!(swap_log_query_pools(1, 2, &[[7u8; 32]]).contains(&hex32(&[7u8; 32])));
        assert!(q.contains("8366a39cc670b4001a1121b8f6a443a643e40951"));
        assert!(!q.contains("http"));
        let id = [7u8; 32];
        let init = init_query(&[id]);
        assert!(init.contains("fromBlock\":\"0x0"));
        assert!(init.contains(&hex32(&id)));
        assert!(!init.contains("eth_getTransactionByHash"));
        let cold = warm_job(None, 1_000_000);
        assert_eq!(cold.from, 1_000_000 - WINDOW_BLOCKS);
        assert!(cold.cold);
        let mark = TapeMark {
            head: 999_000,
            pools: vec![[1u8; 32]],
        };
        let gap = warm_job(Some(&mark), 1_000_000);
        assert_eq!(gap.from, 999_001);
        assert!(!gap.cold);
        let stale = TapeMark {
            head: 1_000,
            pools: vec![[1u8; 32]],
        };
        assert!(warm_job(Some(&stale), 1_000_000).cold);
        let hash = [1u8; 32];
        let txs = txs_query(&[hash]);
        assert!(txs.contains("eth_getTransactionByHash"));
        assert!(!txs.contains("eth_getBlockByNumber"));
        let body = r#"[{"result":{"hash":"0x1111111111111111111111111111111111111111111111111111111111111111","from":"0xabc"}}]"#;
        assert_eq!(senders_in_txs(body).len(), 1);
    }

    #[test]
    fn usdg_is_the_spend_and_meta_is_the_pool() {
        let usdg = addr(b"5fc5360d0400a0fd4f2af552add042d716f1d168");
        let meta = addr(b"c0d6457c16cc70d6790dd43521c899c87ce02f35");
        assert!(spend_asset(&usdg));
        assert!(spend_asset(&[0u8; 20]));
        assert!(!spend_asset(&meta));
    }

    #[test]
    fn a_print_older_than_six_hours_leaves_the_window() {
        let head = 1_000_000u64;
        assert!(in_scoring_window(head - WINDOW_BLOCKS, head));
        assert!(!in_scoring_window(head - WINDOW_BLOCKS - 1, head));
    }

    #[test]
    fn payload_scan_sees_a_known_pool_and_ignores_a_stranger() {
        let id = [7u8; 32];
        let mut payload = vec![0u8; 4];
        payload.extend_from_slice(&id);
        let other = [8u8; 32];
        assert_eq!(pool_ids_in_payload(&payload, &[id, other]), vec![id]);
        assert!(pool_ids_in_payload(&[1, 2, 3], &[id]).is_empty());
    }

    #[test]
    fn call_fails_on_revert_null_and_dust() {
        assert!(!call_passes(r#"{"error":{"code":3}}"#, 0));
        assert!(!call_passes(r#"{"jsonrpc":"2.0","result":null}"#, 0));
        assert!(!call_passes(r#"{"jsonrpc":"2.0","result":"0x0"}"#, 0));
        assert!(!call_passes(r#"{"jsonrpc":"2.0","result":"0x1"}"#, 1));
        assert!(call_passes(r#"{"jsonrpc":"2.0","result":"0x2"}"#, 1));
    }

    #[test]
    fn sell_submits_at_buy_plus_5_and_retries_without_moving_early() {
        let open = Bag::Open {
            symbol: "ZPK".into(),
            sell_at: 105,
        };
        assert_eq!(sell_step(&open, 100), SellStep::Wait);
        assert_eq!(sell_step(&open, 103), SellStep::Wait);
        assert_eq!(sell_step(&open, 104), SellStep::Submit);
        let retry = Bag::Retrying {
            symbol: "ZPK".into(),
        };
        assert_eq!(sell_step(&retry, 110), SellStep::Submit);
        assert_eq!(sell_step(&Bag::Flat, 110), SellStep::Hold);
    }
}
