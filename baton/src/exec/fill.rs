use std::time::Duration;

use serde_json::Value;

/// Wall-clock budget to wait for a signature to appear in a slot.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(12);
/// Poll interval for `getSignatureStatuses` after send.
pub const CONFIRM_POLL: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigStatus {
    Ok,
    Err,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmStep {
    DoneOk,
    DoneErr,
    SendRpc,
    Wait,
    GiveUp,
}

/// Drive confirm: Jito ack is not a fill. Missing status gets one RPC
/// rebroadcast of the same bytes, then wait until land / fail / timeout.
pub fn confirm_step(status: Option<SigStatus>, rpc_sent: bool, timed_out: bool) -> ConfirmStep {
    match status {
        Some(SigStatus::Ok) => ConfirmStep::DoneOk,
        Some(SigStatus::Err) => ConfirmStep::DoneErr,
        None if timed_out => ConfirmStep::GiveUp,
        None if !rpc_sent => ConfirmStep::SendRpc,
        None => ConfirmStep::Wait,
    }
}

/// Parse `getSignatureStatuses` **result** (`{ value: [status|null] }`).
/// Also accepts a full JSON-RPC envelope.
pub fn parse_sig_status(v: &Value) -> Option<SigStatus> {
    let slot = v
        .pointer("/value/0")
        .or_else(|| v.pointer("/result/value/0"))?;
    if slot.is_null() {
        return None;
    }
    match slot.get("err") {
        Some(err) if !err.is_null() => Some(SigStatus::Err),
        _ => Some(SigStatus::Ok),
    }
}

fn token_amount_for(balances: &Value, owner: &str, mint: &str) -> u64 {
    let Some(arr) = balances.as_array() else {
        return 0;
    };
    for b in arr {
        let Some(m) = b.get("mint").and_then(|x| x.as_str()) else {
            continue;
        };
        let Some(o) = b.get("owner").and_then(|x| x.as_str()) else {
            continue;
        };
        if m != mint || o != owner {
            continue;
        }
        if let Some(amt) = b
            .pointer("/uiTokenAmount/amount")
            .and_then(|x| x.as_str())
            .and_then(|s| s.parse().ok())
        {
            return amt;
        }
    }
    0
}

/// Post minus pre token raw for `owner`+`mint`. Missing pre row counts as 0.
pub fn parse_token_delta(tx: &Value, owner: &str, mint: &str) -> Option<u64> {
    let meta = tx.get("meta").or_else(|| tx.pointer("/meta"))?;
    if meta.get("err").map(|e| !e.is_null()).unwrap_or(false) {
        return None;
    }
    let pre = meta
        .get("preTokenBalances")
        .map(|b| token_amount_for(b, owner, mint))
        .unwrap_or(0);
    let post = meta
        .get("postTokenBalances")
        .map(|b| token_amount_for(b, owner, mint))
        .unwrap_or(0);
    post.checked_sub(pre)
}

pub fn whole_tokens_from_raw(raw: u64, decimals: u8) -> f64 {
    raw as f64 / 10f64.powi(i32::from(decimals))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn jito_ack_without_status_is_not_a_fill() {
        assert_eq!(
            confirm_step(None, false, false),
            ConfirmStep::SendRpc,
            "accepted-but-missing must RPC-fallback, not invent a bag"
        );
        assert_eq!(confirm_step(None, true, false), ConfirmStep::Wait);
        assert_eq!(confirm_step(None, true, true), ConfirmStep::GiveUp);
        assert_eq!(
            confirm_step(Some(SigStatus::Ok), false, true),
            ConfirmStep::DoneOk
        );
        assert_eq!(
            confirm_step(Some(SigStatus::Err), false, false),
            ConfirmStep::DoneErr
        );
    }

    #[test]
    fn parse_sig_status_null_is_missing() {
        let v = json!({ "value": [null] });
        assert_eq!(parse_sig_status(&v), None);
        let envelope = json!({ "result": { "value": [null] } });
        assert_eq!(parse_sig_status(&envelope), None);
    }

    #[test]
    fn parse_sig_status_err_and_ok() {
        let ok =
            json!({ "value": [{ "slot": 1, "err": null, "confirmationStatus": "confirmed" }] });
        assert_eq!(parse_sig_status(&ok), Some(SigStatus::Ok));
        let err = json!({ "value": [{ "slot": 1, "err": { "InstructionError": [0, "Custom"] } }] });
        assert_eq!(parse_sig_status(&err), Some(SigStatus::Err));
    }

    #[test]
    fn parse_token_delta_credits_mint() {
        let owner = "2mUidKEh2vARRad9zCxosi9BhkvVC2YKitz1AYuf6Vts";
        let mint = "ALAsGUCCUC6YemESZuojNa3SVeJcB7ptUMRhDX8xhPa";
        let tx = json!({
            "meta": {
                "err": null,
                "preTokenBalances": [{
                    "mint": mint,
                    "owner": owner,
                    "uiTokenAmount": { "amount": "0", "decimals": 6 }
                }],
                "postTokenBalances": [{
                    "mint": mint,
                    "owner": owner,
                    "uiTokenAmount": { "amount": "22100", "decimals": 6 }
                }]
            }
        });
        assert_eq!(parse_token_delta(&tx, owner, mint), Some(22100));
        assert!((whole_tokens_from_raw(22100, 6) - 0.0221).abs() < 1e-12);
    }

    #[test]
    fn parse_token_delta_failed_tx_is_none() {
        let tx = json!({ "meta": { "err": { "InstructionError": [0, "Custom"] } } });
        assert_eq!(parse_token_delta(&tx, "o", "m"), None);
    }

    #[test]
    fn confirm_timeout_and_poll_are_off_the_subscribe_path() {
        assert!(CONFIRM_TIMEOUT.as_secs() >= 8 && CONFIRM_TIMEOUT.as_secs() <= 20);
        assert!(CONFIRM_POLL.as_millis() >= 200 && CONFIRM_POLL.as_millis() <= 1000);
    }
}
