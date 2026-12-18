use crate::feed::FeedTx;
use alloy::primitives::{Address, U256};

pub const NATIVE_DIST: [u8; 4] = [0xb1, 0x90, 0x2e, 0x28];
pub const COLLECT_NATIVE: [u8; 4] = [0xa2, 0xa1, 0xcf, 0x85];

pub fn dafc_addr() -> Address {
    "0xdafc3CA22992E08229885f59af0201C3DCFCc8F4"
        .parse()
        .unwrap()
}

pub fn distributor_base() -> Address {
    "0x79FC35DB9F8Cf4A9D5b89dDF663f77eEe3CDc33a"
        .parse()
        .unwrap()
}

pub fn never_arm() -> Vec<Address> {
    vec![
        dafc_addr(),
        distributor_base(),
        "0xca11bde05977b3631167028862be2a173976ca11"
            .parse()
            .unwrap(), // Multicall3
        "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
            .parse()
            .unwrap(), // Instant launcher
        "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
            .parse()
            .unwrap(), // Instant strategy
        "0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"
            .parse()
            .unwrap(), // Pons v1 factory
        "0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e"
            .parse()
            .unwrap(), // Pons v2 factory
        "0x3711cea4feade896c913c68f01eda97cb06d1a42"
            .parse()
            .unwrap(), // PonsV2LaunchDeployer
        "0xcaf681a66d020601342297493863e78c959e5cb2"
            .parse()
            .unwrap(), // caf681
        "0x4cd00e387622c35bddb9b4c962c136462338bc31"
            .parse()
            .unwrap(), // RelayDepository
        "0xb92fe925dc43a0ecde6c8b1a2709c170ec4fff4f"
            .parse()
            .unwrap(), // RelayRouter
        "0x0bd7d308f8e1639fab988df18a8011f41eacad73"
            .parse()
            .unwrap(), // WETH
        "0x736d76699c26d0d966744cae304c000d471f7f35"
            .parse()
            .unwrap(), // Pons locker
        "0xada5bb90d0de0bd1b6f3938708f49295a8d1f7cb"
            .parse()
            .unwrap(), // Relay solver ada5
    ]
}

pub fn is_never_arm(addr: Address) -> bool {
    never_arm().contains(&addr)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeDist {
    pub caller: Address,
    pub recipients: Vec<Address>,
    pub amounts: Vec<U256>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectNative {
    pub from: Address,
    pub to: Address,
}

fn is_rail_contract(to: Option<Address>) -> bool {
    matches!(to, Some(t) if t == dafc_addr() || t == distributor_base())
}

fn words(data: &[u8]) -> Vec<[u8; 32]> {
    data.chunks_exact(32)
        .map(|chunk| {
            let mut word = [0u8; 32];
            word.copy_from_slice(chunk);
            word
        })
        .collect()
}

fn decode_address_word(word: &[u8; 32]) -> Address {
    Address::from_slice(&word[12..32])
}

fn decode_address_uint_arrays(data: &[u8], skip_words: usize) -> Option<(Vec<Address>, Vec<U256>)> {
    let ws = words(data);
    if ws.len() < skip_words + 2 {
        return None;
    }
    let off1 = usize::try_from(U256::from_be_bytes(ws[skip_words]) / U256::from(32)).ok()?;
    let off2 = usize::try_from(U256::from_be_bytes(ws[skip_words + 1]) / U256::from(32)).ok()?;
    if off1 >= ws.len() || off2 >= ws.len() {
        return None;
    }
    let n1: usize = U256::from_be_bytes(ws[off1]).try_into().ok()?;
    let n2: usize = U256::from_be_bytes(ws[off2]).try_into().ok()?;
    let mut addrs = Vec::with_capacity(n1);
    for i in 0..n1 {
        if off1 + 1 + i >= ws.len() {
            break;
        }
        addrs.push(decode_address_word(&ws[off1 + 1 + i]));
    }
    let mut amts = Vec::with_capacity(n2);
    for i in 0..n2 {
        if off2 + 1 + i >= ws.len() {
            break;
        }
        amts.push(U256::from_be_bytes(ws[off2 + 1 + i]));
    }
    Some((addrs, amts))
}

pub fn decode_native_dist(tx: &FeedTx) -> Option<NativeDist> {
    if !is_rail_contract(tx.to) {
        return None;
    }
    let input = tx.input.as_ref();
    if input.len() < 4 || input[0..4] != NATIVE_DIST {
        return None;
    }
    let (recipients, amounts) = decode_address_uint_arrays(&input[4..], 0)?;
    Some(NativeDist {
        caller: tx.from,
        recipients,
        amounts,
    })
}

pub fn decode_collect_native(tx: &FeedTx) -> Option<CollectNative> {
    if !is_rail_contract(tx.to) {
        return None;
    }
    let input = tx.input.as_ref();
    if input.len() < 4 + 32 || input[0..4] != COLLECT_NATIVE {
        return None;
    }
    let ws = words(&input[4..]);
    if ws.is_empty() {
        return None;
    }
    Some(CollectNative {
        from: tx.from,
        to: decode_address_word(&ws[0]),
    })
}

fn filter_arm_candidates(candidates: impl IntoIterator<Item = Address>) -> Vec<Address> {
    candidates
        .into_iter()
        .filter(|a| !is_never_arm(*a))
        .collect()
}

pub fn arm_candidates_native_dist(d: &NativeDist) -> Vec<Address> {
    let mut candidates = vec![d.caller];
    candidates.extend(d.recipients.iter().copied());
    filter_arm_candidates(candidates)
}

pub fn arm_candidates_native_dist_recipients_only(d: &NativeDist) -> Vec<Address> {
    filter_arm_candidates(d.recipients.iter().copied())
}

pub fn arm_candidates_collect(c: &CollectNative) -> Vec<Address> {
    filter_arm_candidates([c.from, c.to])
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{Bytes, B256};

    fn feed(to: Address, from: Address, selector: [u8; 4], tail: Vec<u8>) -> FeedTx {
        let mut input = selector.to_vec();
        input.extend(tail);
        FeedTx {
            tx_hash: B256::ZERO,
            from,
            to: Some(to),
            input: Bytes::from(input),
            value: U256::ZERO,
            timestamp: None,
        }
    }

    #[test]
    fn native_dist_one_recipient_arms_caller_and_recip() {
        let dafc = dafc_addr();
        let caller: Address = "0xa307efe348e836ac45c2acba0bfd2d8146573c1a"
            .parse()
            .unwrap();
        let recip: Address = "0x900a2351c8cde743153eca10ea2565c74885a628"
            .parse()
            .unwrap();
        // ABI: offset 0x40, offset 0x80, len 1, recip, len 1, 0.105 ether
        let mut tail = vec![0u8; 32 * 6];
        tail[31] = 0x40;
        tail[63] = 0x80;
        tail[95] = 0x01;
        tail[108..128].copy_from_slice(recip.as_slice());
        tail[159] = 0x01;
        U256::from(105_000_000_000_000_000u128)
            .to_be_bytes::<32>()
            .iter()
            .enumerate()
            .for_each(|(i, b)| tail[160 + i] = *b);
        let tx = feed(dafc, caller, NATIVE_DIST, tail);
        let d = decode_native_dist(&tx).expect("decode");
        assert_eq!(d.caller, caller);
        assert_eq!(d.recipients, vec![recip]);
        let mut arms = arm_candidates_native_dist(&d);
        arms.sort();
        let mut want = vec![caller, recip];
        want.sort();
        assert_eq!(arms, want);
    }

    #[test]
    fn native_dist_to_router_is_ignored() {
        let router: Address = "0xcaf681a66d020601342297493863e78c959e5cb2"
            .parse()
            .unwrap();
        let tx = feed(router, Address::from([1; 20]), NATIVE_DIST, vec![0u8; 192]);
        assert!(decode_native_dist(&tx).is_none());
    }

    #[test]
    fn base_native_dist_uses_same_decoder() {
        let base = distributor_base();
        let caller: Address = "0xa307efe348e836ac45c2acba0bfd2d8146573c1a"
            .parse()
            .unwrap();
        let recip: Address = "0x900a2351c8cde743153eca10ea2565c74885a628"
            .parse()
            .unwrap();
        let mut tail = vec![0u8; 32 * 6];
        tail[31] = 0x40;
        tail[63] = 0x80;
        tail[95] = 0x01;
        tail[108..128].copy_from_slice(recip.as_slice());
        tail[159] = 0x01;
        U256::from(1u8)
            .to_be_bytes::<32>()
            .iter()
            .enumerate()
            .for_each(|(i, b)| tail[160 + i] = *b);
        let tx = feed(base, caller, NATIVE_DIST, tail);

        let decoded = decode_native_dist(&tx).expect("decode");
        let candidates = arm_candidates_native_dist(&decoded);

        assert!(candidates.contains(&recip));
        assert!(!candidates.contains(&base));
    }

    #[test]
    fn recipients_only_native_dist_skips_caller() {
        let caller: Address = "0xa307efe348e836ac45c2acba0bfd2d8146573c1a"
            .parse()
            .unwrap();
        let recip: Address = "0x900a2351c8cde743153eca10ea2565c74885a628"
            .parse()
            .unwrap();
        let dist = NativeDist {
            caller,
            recipients: vec![recip],
            amounts: vec![U256::from(1u8)],
        };

        let candidates = arm_candidates_native_dist_recipients_only(&dist);
        assert_eq!(candidates, vec![recip]);
    }

    #[test]
    fn collect_native_arms_from_and_to_but_not_ada5() {
        let dafc = dafc_addr();
        let from: Address = "0xc915f7d3f82318d315b97e1e43414affe8c7a384"
            .parse()
            .unwrap();
        let sink: Address = "0x9d09d20b9a0a2e3110f49c28baaf7cf7efe6c6ac"
            .parse()
            .unwrap();
        let ada5: Address = "0xada5bb90d0de0bd1b6f3938708f49295a8d1f7cb"
            .parse()
            .unwrap();
        let mut word = [0u8; 32];
        word[12..].copy_from_slice(sink.as_slice());
        let tx = feed(dafc, from, COLLECT_NATIVE, word.to_vec());
        let c = decode_collect_native(&tx).unwrap();
        assert_eq!(c.from, from);
        assert_eq!(c.to, sink);
        let arms = arm_candidates_collect(&c);
        assert!(arms.contains(&from) && arms.contains(&sink));
        assert!(is_never_arm(ada5));
        assert!(!arm_candidates_collect(&CollectNative { from, to: ada5 }).contains(&ada5));
    }

    #[test]
    fn never_arm_includes_dafc_and_multicall() {
        assert!(is_never_arm(dafc_addr()));
        let mc: Address = "0xca11bde05977b3631167028862be2a173976ca11"
            .parse()
            .unwrap();
        assert!(is_never_arm(mc));
    }
}
