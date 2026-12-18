use crate::detect::is_never_arm;
use crate::detect::pointers::PointerState;
use crate::feed::FeedTx;
use alloy::primitives::{Address, U256};

pub const SIZE_SHOOTERS: [u8; 4] = [0xea, 0x5e, 0xf1, 0x89];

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

pub fn decode_address_uint_arrays(
    data: &[u8],
    skip_words: usize,
) -> Option<(Vec<Address>, Vec<U256>)> {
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

pub fn is_helper_creator(from: Address, pointers: &PointerState) -> bool {
    from == pointers.treasury
        || from == pointers.operator
        || pointers.candidate.as_ref().is_some_and(|c| c.addr == from)
}

pub fn observe_helper_from_size(tx: &FeedTx, pointers: &PointerState) -> Option<Address> {
    if !is_helper_creator(tx.from, pointers) {
        return None;
    }
    let to = tx.to?;
    if is_never_arm(to) || to == pointers.treasury || to == pointers.operator {
        return None;
    }
    if pointers.helper == Some(to) {
        return None;
    }
    let input = tx.input.as_ref();
    if input.len() < 4 || input[0..4] != SIZE_SHOOTERS {
        return None;
    }
    Some(to)
}

pub fn decode_size_shooters(tx: &FeedTx, helper: Option<Address>) -> Option<Vec<Address>> {
    let helper = helper?;
    if is_never_arm(helper) {
        return None;
    }
    if tx.to != Some(helper) {
        return None;
    }
    let input = tx.input.as_ref();
    if input.len() < 4 || input[0..4] != SIZE_SHOOTERS {
        return None;
    }
    let (targets, _amounts) = decode_address_uint_arrays(&input[4..], 0)?;
    Some(targets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{Bytes, B256};

    fn encode_one_target(target: Address, amount: U256) -> Vec<u8> {
        let mut tail = vec![0u8; 32 * 6];
        tail[31] = 0x40;
        tail[63] = 0x80;
        tail[95] = 0x01;
        tail[108..128].copy_from_slice(target.as_slice());
        tail[159] = 0x01;
        amount
            .to_be_bytes::<32>()
            .iter()
            .enumerate()
            .for_each(|(i, b)| tail[160 + i] = *b);
        tail
    }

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
    fn size_shooters_decodes_one_target() {
        let helper = Address::from([0xac; 20]);
        let target = Address::from([0xfa; 20]);
        let tx = feed(
            helper,
            Address::from([0x62; 20]),
            SIZE_SHOOTERS,
            encode_one_target(target, U256::from(1u8)),
        );
        assert_eq!(decode_size_shooters(&tx, Some(helper)), Some(vec![target]));
    }

    #[test]
    fn empty_helper_does_not_decode_size_shooters() {
        let tx = feed(
            Address::from([0x11; 20]),
            Address::from([0x22; 20]),
            SIZE_SHOOTERS,
            encode_one_target(Address::from([0xfa; 20]), U256::from(1u8)),
        );
        assert!(decode_size_shooters(&tx, None).is_none());
    }

    #[test]
    fn wrong_selector_does_not_decode() {
        let helper = Address::from([0xac; 20]);
        let tx = feed(
            helper,
            Address::from([0x62; 20]),
            [0xb1, 0x90, 0x2e, 0x28],
            encode_one_target(Address::from([0xfa; 20]), U256::from(1u8)),
        );
        assert!(decode_size_shooters(&tx, Some(helper)).is_none());
    }

    fn seed_pointers() -> crate::detect::PointerState {
        crate::detect::PointerState {
            treasury: Address::from([0x03; 20]),
            operator: Address::from([0xb3; 20]),
            helper: Some(Address::from([0x7b; 20])),
            candidate: None,
        }
    }

    #[test]
    fn treasury_ea5ef189_to_new_contract_is_helper() {
        let p = seed_pointers();
        let created = Address::from([0x0f; 20]);
        let tx = feed(
            created,
            p.treasury,
            SIZE_SHOOTERS,
            encode_one_target(Address::from([0xfa; 20]), U256::from(1u8)),
        );
        assert_eq!(observe_helper_from_size(&tx, &p), Some(created));
    }

    #[test]
    fn stranger_ea5ef189_is_not_helper() {
        let p = seed_pointers();
        let created = Address::from([0x0f; 20]);
        let tx = feed(
            created,
            Address::from([0x99; 20]),
            SIZE_SHOOTERS,
            encode_one_target(Address::from([0xfa; 20]), U256::from(1u8)),
        );
        assert!(observe_helper_from_size(&tx, &p).is_none());
    }

    #[test]
    fn treasury_create_is_helper_creator() {
        let p = seed_pointers();
        assert!(is_helper_creator(p.treasury, &p));
        assert!(is_helper_creator(p.operator, &p));
        assert!(!is_helper_creator(Address::from([0x99; 20]), &p));
    }
}
