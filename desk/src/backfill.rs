use crate::detect::{eth_wei, observe_smash, Candidate, PointerState};
use crate::feed::FeedTx;
use alloy::primitives::{Address, Bytes, B256};
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::collections::HashMap;

pub fn display_backfill_error(error: &anyhow::Error) -> String {
    display_rpc_error(&format!("{error:#}"))
}

pub fn display_rpc_error(error: &impl std::fmt::Display) -> String {
    redact_rpc_secrets(&error.to_string())
}

fn redact_rpc_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let lower = rest.to_ascii_lowercase();
        let next = ["wss://", "ws://", "https://", "http://"]
            .into_iter()
            .filter_map(|scheme| lower.find(scheme).map(|idx| (idx, scheme.len())))
            .min_by_key(|(idx, _)| *idx);
        let Some((idx, scheme_len)) = next else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..idx]);
        out.push_str("[redacted]");
        let tail = &rest[idx + scheme_len..];
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ',' | '"' | '\'' | '<' | '>'))
            .unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out
}

pub fn parse_alchemy_smashes(
    json: &str,
    pointers: &PointerState,
    since_unix: Option<i64>,
) -> Vec<Candidate> {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let transfers = root
        .pointer("/result/transfers")
        .or_else(|| root.get("transfers"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut smashes = Vec::new();
    for transfer in transfers {
        let Some(tx) = transfer_to_feed_tx(&transfer) else {
            continue;
        };
        if let Some(candidate) = observe_smash(&tx, pointers) {
            if since_unix.is_some_and(|min| candidate.at_unix <= min) {
                continue;
            }
            smashes.push(candidate);
        }
    }
    smashes
}

pub fn feed_txs_from_alchemy_json(json: &str) -> Vec<FeedTx> {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let transfers = root
        .pointer("/result/transfers")
        .or_else(|| root.get("transfers"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    transfers
        .iter()
        .filter_map(transfer_to_feed_tx)
        .collect()
}

fn transfer_to_feed_tx(transfer: &Value) -> Option<FeedTx> {
    let from: Address = transfer.get("from")?.as_str()?.parse().ok()?;
    let to: Address = transfer.get("to")?.as_str()?.parse().ok()?;
    let value = transfer.get("value")?.as_f64()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let hash = transfer
        .get("hash")
        .and_then(Value::as_str)
        .and_then(|h| h.parse().ok())
        .unwrap_or(B256::ZERO);
    let timestamp = transfer
        .pointer("/metadata/blockTimestamp")
        .and_then(Value::as_str)
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.timestamp() as u64);
    Some(FeedTx {
        tx_hash: hash,
        from,
        to: Some(to),
        input: Bytes::new(),
        value: eth_wei(value),
        timestamp,
    })
}

pub fn alchemy_transfers_params(from: Address) -> Value {
    serde_json::json!([{
        "fromAddress": format!("{from:#x}"),
        "category": ["external"],
        "order": "desc",
        "maxCount": "0x64",
        "excludeZeroValue": true
    }])
}

pub async fn fetch_alchemy_transfers(rpc: &str, from: Address) -> Result<String> {
    let provider = alloy::providers::ProviderBuilder::new()
        .on_http(rpc.parse().map_err(|_| anyhow!("parse alchemy rpc url"))?);
    let resp: Value = alloy::providers::Provider::raw_request(
        &provider,
        "alchemy_getAssetTransfers".into(),
        alchemy_transfers_params(from),
    )
    .await
    .map_err(|_| anyhow!("alchemy_getAssetTransfers"))?;
    serde_json::to_string(&resp).map_err(|_| anyhow!("serialize alchemy transfers"))
}

pub fn fold_smashes(pointers: &mut PointerState, txs: &[FeedTx]) {
    let mut ordered = txs.to_vec();
    ordered.sort_by_key(|tx| tx.timestamp.unwrap_or(0));
    for tx in &ordered {
        if let Some(candidate) = observe_smash(tx, pointers) {
            pointers.candidate = Some(candidate);
        }
    }
}

pub fn resume_smash_chain(
    mut pointers: PointerState,
    pages: &HashMap<Address, Vec<FeedTx>>,
    max_hops: usize,
) -> PointerState {
    let mut hops = 0usize;
    if pointers.candidate.is_none() {
        let mut txs = Vec::new();
        for from in [pointers.treasury, pointers.operator] {
            if let Some(page) = pages.get(&from) {
                txs.extend(page.iter().cloned());
            }
        }
        fold_smashes(&mut pointers, &txs);
        hops += 1;
    }
    while hops < max_hops {
        let Some(candidate) = pointers.candidate.clone() else {
            break;
        };
        let Some(page) = pages.get(&candidate.addr) else {
            break;
        };
        let later: Vec<FeedTx> = page
            .iter()
            .filter(|tx| tx.timestamp.unwrap_or(0) as i64 > candidate.at_unix)
            .cloned()
            .collect();
        if later.is_empty() {
            break;
        }
        let prev = candidate.addr;
        fold_smashes(&mut pointers, &later);
        hops += 1;
        if pointers
            .candidate
            .as_ref()
            .is_some_and(|next| next.addr == prev)
        {
            break;
        }
    }
    pointers
}

#[cfg(test)]
fn seed_pointers() -> PointerState {
    PointerState {
        treasury: "0xc715f67de7644ef7BA77e9255F1dE86D7DAAB65D"
            .parse()
            .unwrap(),
        operator: "0x62A89722B96991a8cE3cF98d877aBbCcc24208E7"
            .parse()
            .unwrap(),
        helper: Some(
            "0xAC166bAf1c8b6370bcfC236778F5796B72cb7968"
                .parse()
                .unwrap(),
        ),
        candidate: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::eth_wei;
    use anyhow::anyhow;
    use std::collections::HashMap;

    fn hoodie_pointers() -> PointerState {
        PointerState {
            treasury: "0xc715f67de7644ef7BA77e9255F1dE86D7DAAB65D"
                .parse()
                .unwrap(),
            operator: "0xb3905acfca9b3ec3ca0b9745b75e1e11fe4b65bc"
                .parse()
                .unwrap(),
            helper: Some(
                "0x7b513d9f4f876b6292c3a6d6eede21af31192dd1"
                    .parse()
                    .unwrap(),
            ),
            candidate: None,
        }
    }

    fn hop1() -> Address {
        "0x5131fa52e4021872cda908d251af4f17cfd46fbf"
            .parse()
            .unwrap()
    }

    fn hop2() -> Address {
        "0x03cf7fe0e59eba1e095c82acaa20d209521e4873"
            .parse()
            .unwrap()
    }

    fn smash_tx(from: Address, to: Address, at_unix: u64) -> FeedTx {
        FeedTx {
            tx_hash: B256::ZERO,
            from,
            to: Some(to),
            input: Bytes::new(),
            value: eth_wei(44.0),
            timestamp: Some(at_unix),
        }
    }

    #[test]
    fn backfill_parser_ignores_9_5454_and_takes_34_eth() {
        let json = include_str!("../tests/testdata/alchemy_outs.json");
        let smashes = parse_alchemy_smashes(json, &seed_pointers(), None);
        assert!(smashes.iter().all(|c| c.wei >= eth_wei(10.0)));
        assert!(!smashes.is_empty());
        let smash_to: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        assert_eq!(smashes.len(), 1);
        assert_eq!(smashes[0].addr, smash_to);
        assert!(smashes[0].wei >= eth_wei(10.0));
        assert!(smashes[0].wei < eth_wei(35.0));
    }

    #[test]
    fn backfill_parser_returns_none_with_watermark_after_34_eth_smash() {
        let json = include_str!("../tests/testdata/alchemy_outs.json");
        let smash_unix = chrono::DateTime::parse_from_rfc3339("2026-08-13T12:01:00.000Z")
            .unwrap()
            .timestamp();
        let smashes = parse_alchemy_smashes(json, &seed_pointers(), Some(smash_unix + 1));
        assert!(smashes.is_empty());
    }

    #[test]
    fn backfill_error_display_omits_alchemy_url_and_key() {
        let url = "https://eth-mainnet.g.alchemy.com/v2/SECRET_KEY_abc123";
        let err = anyhow!("error sending request for url ({url}): connection refused")
            .context("parse alchemy rpc url");
        let shown = display_backfill_error(&err);
        assert!(
            !shown.contains("SECRET_KEY"),
            "backfill error leaked key: {shown}"
        );
        assert!(
            !shown.contains(url),
            "backfill error leaked rpc url: {shown}"
        );
        assert!(
            !shown.contains("alchemy.com"),
            "backfill error leaked host: {shown}"
        );
    }

    #[test]
    fn alloy_shaped_error_is_redacted_before_append_event() {
        let error =
            "error sending request for url (https://eth-mainnet.g.alchemy.com/v2/SECRET_KEY): connection refused";
        let shown = format!("launch failed: {}", display_rpc_error(&error));
        assert!(!shown.contains("SECRET_KEY"), "event leaked key: {shown}");
        assert!(
            !shown.contains("https://eth-mainnet.g.alchemy.com/v2/SECRET_KEY"),
            "event leaked rpc url: {shown}"
        );
        assert!(!shown.contains("alchemy.com"), "event leaked host: {shown}");
        assert!(
            shown.contains("[redacted]"),
            "expected redaction marker: {shown}"
        );
        assert!(
            shown.starts_with("launch failed:"),
            "event prefix missing: {shown}"
        );
    }

    #[test]
    fn parse_alchemy_smashes_first_hit_is_not_the_terminal_on_two_hops() {
        let p = hoodie_pointers();
        let mut pages = HashMap::new();
        pages.insert(
            p.operator,
            vec![smash_tx(p.operator, hop1(), 1_787_209_376)],
        );
        pages.insert(hop1(), vec![smash_tx(hop1(), hop2(), 1_787_210_621)]);
        let first_only = pages
            .get(&p.operator)
            .and_then(|txs| txs.first())
            .and_then(|tx| observe_smash(tx, &p));
        assert_eq!(first_only.as_ref().unwrap().addr, hop1());
        let walked = resume_smash_chain(p, &pages, 8);
        assert_eq!(walked.candidate.as_ref().unwrap().addr, hop2());
        assert_ne!(
            first_only.as_ref().unwrap().addr,
            walked.candidate.as_ref().unwrap().addr
        );
    }

    #[test]
    fn hoodie_two_hop_fold_terminals_on_03cf() {
        let p = hoodie_pointers();
        let txs = vec![
            smash_tx(p.operator, hop1(), 1_787_209_376),
            smash_tx(hop1(), hop2(), 1_787_210_621),
        ];
        let mut pages = HashMap::new();
        pages.insert(p.operator, vec![txs[0].clone()]);
        pages.insert(hop1(), vec![txs[1].clone()]);
        let out = resume_smash_chain(p, &pages, 8);
        assert_eq!(out.candidate.as_ref().unwrap().addr, hop2());
        assert_eq!(out.candidate.as_ref().unwrap().from, hop1());
    }

    #[test]
    fn desc_ordered_list_still_terminals_on_03cf() {
        let p = hoodie_pointers();
        let mut pages = HashMap::new();
        pages.insert(
            p.operator,
            vec![smash_tx(p.operator, hop1(), 1_787_209_376)],
        );
        pages.insert(hop1(), vec![smash_tx(hop1(), hop2(), 1_787_210_621)]);
        let out = resume_smash_chain(p, &pages, 8);
        assert_eq!(out.candidate.as_ref().unwrap().addr, hop2());
    }

    #[test]
    fn persisted_5131fa_walks_to_03cf() {
        let mut p = hoodie_pointers();
        p.candidate = Some(Candidate {
            addr: hop1(),
            from: p.operator,
            wei: eth_wei(44.0),
            at_unix: 1_787_209_376,
        });
        let mut pages = HashMap::new();
        pages.insert(
            hop1(),
            vec![
                smash_tx(p.operator, hop1(), 1_787_209_376),
                smash_tx(hop1(), hop2(), 1_787_210_621),
            ],
        );
        let out = resume_smash_chain(p, &pages, 8);
        assert_eq!(out.candidate.as_ref().unwrap().addr, hop2());
    }

    #[test]
    fn empty_candidate_ignores_watermark_and_still_finds_03cf() {
        let p = hoodie_pointers();
        let mut pages = HashMap::new();
        pages.insert(
            p.operator,
            vec![smash_tx(p.operator, hop1(), 1_787_209_376)],
        );
        pages.insert(hop1(), vec![smash_tx(hop1(), hop2(), 1_787_210_621)]);
        let out = resume_smash_chain(p, &pages, 8);
        assert_eq!(out.candidate.as_ref().unwrap().addr, hop2());
    }

    #[test]
    fn hop_cap_stops_at_eight_replacements() {
        let p = hoodie_pointers();
        let mut pages: HashMap<Address, Vec<FeedTx>> = HashMap::new();
        let mut from = p.operator;
        for i in 0..10u8 {
            let mut to_bytes = [i.saturating_add(1); 20];
            to_bytes[0] = 0x51;
            let to = Address::from(to_bytes);
            pages
                .entry(from)
                .or_default()
                .push(smash_tx(from, to, 1_787_209_376 + u64::from(i)));
            from = to;
        }
        let operator = p.operator;
        let out = resume_smash_chain(p, &pages, 8);
        assert!(out.candidate.is_some());
        let terminal = out.candidate.unwrap();
        assert_eq!(terminal.at_unix, 1_787_209_376 + 7);
        let mut n = 0usize;
        let mut cur = operator;
        while cur != terminal.addr {
            let Some(page) = pages.get(&cur) else {
                break;
            };
            let Some(tx) = page.first() else {
                break;
            };
            let Some(next) = tx.to else {
                break;
            };
            n += 1;
            cur = next;
        }
        assert_eq!(n, 8);
        let ninth = pages
            .values()
            .flatten()
            .filter(|tx| tx.timestamp == Some(1_787_209_376 + 8))
            .last()
            .and_then(|tx| tx.to);
        assert_ne!(Some(terminal.addr), ninth);
    }
}
