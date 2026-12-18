use crate::detect::hotset::HotSet;
use crate::detect::never_arm::{hopper_max, hopper_min, is_never_arm, leftover_min};
use crate::feed::FeedTx;
use alloy::primitives::{Address, B256, U256};
use serde_json::Value;

pub const RH_CHAIN: u64 = 4663;
pub const BASE_CHAIN: u64 = 8453;
pub const SOLANA_CHAIN: u64 = 792703809;
/// Relay leftover dump (HOLLUP/NOOT piggy bank). Not an EVM hopper. Do not arm.
pub const SOLANA_SINK: &str = "HEd6xNAt6ja9MdYYZpnfzcfStfx5xMR7yCV4d8H8fyG6";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayIntent {
    pub user: String,
    pub recipient: String,
    pub dest_chain: u64,
    pub amount_wei: U256,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayArm {
    Hopper(Address),
    Shuttle(Address),
}

pub fn observe_hopper_relay_deposit(
    tx: &FeedTx,
    hot: &HotSet,
    unix: i64,
    ttl_secs: u64,
    relay_depository: Address,
) -> Option<B256> {
    if tx.to != Some(relay_depository) {
        return None;
    }
    if tx.value < leftover_min() {
        return None;
    }
    if !hot.is_hot(tx.from, unix, ttl_secs) {
        return None;
    }
    Some(tx.tx_hash)
}

pub fn parse_relay_requests(v: &Value) -> Vec<RelayIntent> {
    let reqs = if let Some(arr) = v.get("requests").and_then(Value::as_array) {
        arr.clone()
    } else if v.get("id").is_some() {
        vec![v.clone()]
    } else {
        Vec::new()
    };
    reqs.into_iter().filter_map(parse_one).collect()
}

fn parse_one(req: Value) -> Option<RelayIntent> {
    let user = req.get("user")?.as_str()?.to_string();
    let recipient = req.get("recipient")?.as_str()?.to_string();
    let dest_chain = first_chain(&req, "outTxs")?;
    let amount_wei = first_value(&req, "inTxs")
        .or_else(|| first_value(&req, "outTxs"))
        .unwrap_or(U256::ZERO);
    Some(RelayIntent {
        user,
        recipient,
        dest_chain,
        amount_wei,
    })
}

fn txs<'a>(req: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    req.get("data")
        .and_then(|d| d.get(key))
        .or_else(|| req.get(key))
        .and_then(Value::as_array)
}

fn first_chain(req: &Value, key: &str) -> Option<u64> {
    txs(req, key)?.first()?.get("chainId")?.as_u64()
}

fn first_value(req: &Value, key: &str) -> Option<U256> {
    let tx = txs(req, key)?.first()?;
    let raw = tx
        .pointer("/data/value")
        .and_then(Value::as_str)
        .or_else(|| tx.get("value").and_then(Value::as_str))?;
    raw.parse().ok()
}

pub fn classify_relay_intent(intent: &RelayIntent) -> Option<RelayArm> {
    if intent.dest_chain == SOLANA_CHAIN || intent.recipient == SOLANA_SINK {
        return None;
    }
    let addr: Address = intent.recipient.parse().ok()?;
    if addr.is_zero() || is_never_arm(addr) {
        return None;
    }
    if intent.dest_chain == RH_CHAIN {
        if intent.amount_wei < hopper_min() || intent.amount_wei > hopper_max() {
            return None;
        }
        return Some(RelayArm::Hopper(addr));
    }
    if intent.amount_wei < leftover_min() {
        return None;
    }
    Some(RelayArm::Shuttle(addr))
}

pub fn relay_dests_for_user(intents: &[RelayIntent], shuttle: Address) -> Vec<RelayArm> {
    intents
        .iter()
        .filter(|intent| {
            intent
                .user
                .parse::<Address>()
                .is_ok_and(|user| user == shuttle)
        })
        .filter_map(classify_relay_intent)
        .collect()
}

pub fn relay_requests_url(base: &str, api_key_set: bool, query: &str) -> String {
    let version = if api_key_set { "v3" } else { "v2" };
    format!(
        "{}/requests/{}?{}",
        base.trim_end_matches('/'),
        version,
        query
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::hotset::HotSet;
    use crate::feed::FeedTx;
    use crate::types::HopperSource;
    use alloy::primitives::{Address, Bytes};

    fn addr(s: &str) -> Address {
        s.parse().unwrap()
    }

    fn load(name: &str) -> Value {
        let path = format!("{}/tests/testdata/{}", env!("CARGO_MANIFEST_DIR"), name);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn leftover_6ab5_classifies_b817_shuttle() {
        let intents = parse_relay_requests(&load("relay_6ab5_leftover.json"));
        assert_eq!(
            classify_relay_intent(&intents[0]),
            Some(RelayArm::Shuttle(addr(
                "0xb8174010b74f2f4718fA1F9a3142Ecb56909678F"
            )))
        );
        assert_eq!(intents[0].dest_chain, BASE_CHAIN);
    }

    #[test]
    fn a037_fill_classifies_hopper() {
        let intents = parse_relay_requests(&load("relay_a037_fill.json"));
        assert_eq!(
            classify_relay_intent(&intents[0]),
            Some(RelayArm::Hopper(addr(
                "0xA037940eFC400cf39D4290CB7EA3f9eC504b7cEF"
            )))
        );
        assert_eq!(intents[0].dest_chain, RH_CHAIN);
    }

    #[test]
    fn solana_sink_is_not_armed() {
        let intents = parse_relay_requests(&load("relay_b817_solana.json"));
        assert_eq!(intents[0].recipient, SOLANA_SINK);
        assert!(classify_relay_intent(&intents[0]).is_none());
    }

    #[test]
    fn user_poll_arms_rh_hoppers_and_drops_solana() {
        let shuttle = addr("0xb8174010b74f2f4718fA1F9a3142Ecb56909678F");
        let intents = parse_relay_requests(&load("relay_b817_user.json"));
        let dests = relay_dests_for_user(&intents, shuttle);
        assert!(dests.contains(&RelayArm::Hopper(addr(
            "0xA037940eFC400cf39D4290CB7EA3f9eC504b7cEF"
        ))));
        assert!(dests.contains(&RelayArm::Hopper(addr(
            "0xE2201B8bcc7d4888B01a5Df3f2583A9F41641577"
        ))));
        assert_eq!(dests.len(), 2);
    }

    #[test]
    fn v2_url_uses_hash_not_fill_tx_hash() {
        let hash = B256::ZERO;
        let url = relay_requests_url("https://api.relay.link", false, &format!("hash={hash:#x}"));
        assert_eq!(
            url,
            "https://api.relay.link/requests/v2?hash=0x0000000000000000000000000000000000000000000000000000000000000000"
        );
        assert!(!url.contains("fillTxHash"));
        let v3 = relay_requests_url("https://api.relay.link/", true, "user=0xb817");
        assert_eq!(v3, "https://api.relay.link/requests/v3?user=0xb817");
    }

    #[test]
    fn hopper_deposit_is_observed() {
        let hopper = addr("0x6ab5eF2efCf63fd9C7DE014BC21612300E46A4Ee");
        let depository = addr("0x4cd00e387622c35bddb9b4c962c136462338bc31");
        let mut hot = HotSet::new();
        hot.upsert(hopper, HopperSource::Lifi, 1_000);
        let tx = FeedTx {
            tx_hash: B256::from([0x35; 32]),
            from: hopper,
            to: Some(depository),
            input: Bytes::new(),
            value: leftover_min(),
            timestamp: Some(1_000),
        };
        assert_eq!(
            observe_hopper_relay_deposit(&tx, &hot, 1_000, 12 * 3600, depository),
            Some(tx.tx_hash)
        );
    }

    #[test]
    fn operator_deposit_is_not_a_hopper_lookup() {
        let operator = addr("0x62A89722B96991a8cE3cF98d877aBbCcc24208E7");
        let depository = addr("0x4cd00e387622c35bddb9b4c962c136462338bc31");
        let hot = HotSet::new();
        let tx = FeedTx {
            tx_hash: B256::from([1; 32]),
            from: operator,
            to: Some(depository),
            input: Bytes::new(),
            value: leftover_min(),
            timestamp: Some(1_000),
        };
        assert!(observe_hopper_relay_deposit(&tx, &hot, 1_000, 12 * 3600, depository).is_none());
    }
}
