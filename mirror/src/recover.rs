use alloy::consensus::{SignableTransaction, Transaction, TxEnvelope};
use alloy::eips::eip2718::Decodable2718;
use alloy::primitives::{keccak256, Address, Bytes, B256, U256};
use rayon::prelude::*;
use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
use secp256k1::{Message, SECP256K1};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredTx {
    pub tx_hash: B256,
    pub from: Address,
    pub to: Option<Address>,
    pub value: U256,
    pub input: Bytes,
}

pub fn recover_one(raw: &[u8]) -> Option<RecoveredTx> {
    let envelope = TxEnvelope::decode_2718(&mut &raw[..]).ok()?;
    let from = recover_native(&envelope)?;
    let to = envelope.to().into_to();
    let input = Bytes::copy_from_slice(envelope.input());
    Some(RecoveredTx {
        tx_hash: *envelope.tx_hash(),
        from,
        to,
        value: envelope.value(),
        input,
    })
}

/// Tx hash from the 2718 envelope. No ECDSA.
pub fn signed_hash(raw: &[u8]) -> Option<B256> {
    let envelope = TxEnvelope::decode_2718(&mut &raw[..]).ok()?;
    Some(*envelope.tx_hash())
}

/// Split payloads a venue `classify`s from the rest. Order preserved. No ECDSA.
pub fn split_claimed<'a>(
    payloads: &'a [Vec<u8>],
    claims: &dyn Fn(Address, [u8; 4]) -> bool,
) -> (Vec<&'a [u8]>, Vec<&'a [u8]>) {
    let mut claimed = Vec::new();
    let mut leftover = Vec::new();
    for raw in payloads {
        match peek_call(raw) {
            Some((to, sel)) if claims(to, sel) => claimed.push(raw.as_slice()),
            _ => leftover.push(raw.as_slice()),
        }
    }
    (claimed, leftover)
}

pub fn recover_parallel(payloads: &[Vec<u8>]) -> Vec<RecoveredTx> {
    payloads
        .par_iter()
        .filter_map(|raw| recover_one(raw))
        .collect()
}

/// Below this many claimed payloads the rayon hand-off costs about what one
/// ECDSA recovery does, so the live path stays serial.
pub const PAR_MIN_CLAIMED: usize = 3;

/// Recover the payloads a venue claimed on a live frame, in block order.
/// Serial under `PAR_MIN_CLAIMED`, parallel at or above. Before this the live
/// path recovered claimed txs one by one, so a busy block N paid one ECDSA
/// (~80 µs on Graviton) per router-bound tx before `detect_txs` could fire —
/// 10–20 claimed txs was 1–2 ms of the `detect_ns` budget. Order is preserved
/// (rayon indexed collect), so `claim_index` and tape order do not change.
pub fn recover_claimed(raws: &[&[u8]]) -> Vec<RecoveredTx> {
    if raws.len() < PAR_MIN_CLAIMED {
        raws.iter().filter_map(|raw| recover_one(raw)).collect()
    } else {
        raws.par_iter().filter_map(|raw| recover_one(raw)).collect()
    }
}

/// `to` and selector from the RLP alone. No ECDSA, no allocation: an RLP walk to the
/// `to` and `data` items (`peek_call_fast`); anything it does not understand goes to
/// the full `decode_2718` (`peek_call_slow`). Contract creations return `None`.
/// `recover_one` still gates every downstream action, so a payload the walker
/// classifies differently from the slow path can neither fire nor shift `claim_index`.
pub fn peek_call(raw: &[u8]) -> Option<(Address, [u8; 4])> {
    match peek_call_fast(raw) {
        Ok(found) => found,
        Err(()) => peek_call_slow(raw),
    }
}

/// The pre-walker peek: full envelope decode. Fallback and test oracle.
pub(crate) fn peek_call_slow(raw: &[u8]) -> Option<(Address, [u8; 4])> {
    let envelope = TxEnvelope::decode_2718(&mut &raw[..]).ok()?;
    let to = envelope.to().into_to()?;
    let input = envelope.input();
    let mut selector = [0u8; 4];
    if input.len() >= 4 {
        selector.copy_from_slice(&input[..4]);
    }
    Some((to, selector))
}

/// RLP item header at `buf[pos]`: `(is_list, payload_start, payload_len)`.
fn rlp_header(buf: &[u8], pos: usize) -> Result<(bool, usize, usize), ()> {
    let b = *buf.get(pos).ok_or(())?;
    match b {
        0x00..=0x7f => Ok((false, pos, 1)),
        0x80..=0xb7 => Ok((false, pos + 1, (b - 0x80) as usize)),
        0xb8..=0xbf => {
            let n = (b - 0xb7) as usize;
            Ok((false, pos + 1 + n, rlp_len(buf, pos + 1, n)?))
        }
        0xc0..=0xf7 => Ok((true, pos + 1, (b - 0xc0) as usize)),
        0xf8..=0xff => {
            let n = (b - 0xf7) as usize;
            Ok((true, pos + 1 + n, rlp_len(buf, pos + 1, n)?))
        }
    }
}

fn rlp_len(buf: &[u8], pos: usize, n: usize) -> Result<usize, ()> {
    if n == 0 || n > 4 {
        return Err(()); // a tx never needs a length wider than 4 bytes
    }
    let bytes = buf.get(pos..pos + n).ok_or(())?;
    Ok(bytes.iter().fold(0usize, |len, &x| (len << 8) | x as usize))
}

/// `Ok(Some)` = call to `to` with selector; `Ok(None)` = contract creation;
/// `Err(())` = shape not understood (use `peek_call_slow`).
pub(crate) fn peek_call_fast(raw: &[u8]) -> Result<Option<(Address, [u8; 4])>, ()> {
    let first = *raw.first().ok_or(())?;
    // (list header offset, index of `to`, index of `data`) per envelope type.
    let (list_at, to_idx, data_idx) = match first {
        0x02 | 0x03 | 0x04 => (1, 5, 7), // 1559 / 4844 / 7702
        0x01 => (1, 4, 6),               // 2930
        0xc0..=0xff => (0, 3, 5),        // legacy
        _ => return Err(()),
    };
    let (is_list, mut pos, len) = rlp_header(raw, list_at)?;
    if !is_list {
        return Err(());
    }
    let end = pos.checked_add(len).ok_or(())?;
    if end > raw.len() {
        return Err(());
    }
    let mut to: Option<Address> = None;
    for idx in 0..=data_idx {
        if pos >= end {
            return Err(());
        }
        let (item_is_list, payload, plen) = rlp_header(raw, pos)?;
        if item_is_list {
            return Err(()); // a list where a scalar belongs (e.g. network-wrapped 4844)
        }
        let item_end = payload.checked_add(plen).ok_or(())?;
        if item_end > end {
            return Err(());
        }
        if idx == to_idx {
            match plen {
                20 => to = Some(Address::from_slice(&raw[payload..item_end])),
                0 => return Ok(None),
                _ => return Err(()),
            }
        } else if idx == data_idx {
            let mut selector = [0u8; 4];
            if plen >= 4 {
                selector.copy_from_slice(&raw[payload..payload + 4]);
            }
            return Ok(Some((to.ok_or(())?, selector)));
        }
        pos = item_end;
    }
    Err(())
}

/// Backlog frames only pay for recovery on payloads a venue claims. A leader
/// sell is always router-bound, so no exit is lost; everything else in an old
/// block is noise we would never act on.
pub fn recover_router_bound(
    payloads: &[Vec<u8>],
    claims: &dyn Fn(Address, [u8; 4]) -> bool,
) -> Vec<RecoveredTx> {
    let picked: Vec<&Vec<u8>> = payloads
        .iter()
        .filter(|raw| peek_call(raw).is_some_and(|(to, sel)| claims(to, sel)))
        .collect();
    picked
        .par_iter()
        .filter_map(|raw| recover_one(raw))
        .collect()
}

pub fn warmup() {
    let _ = recover_one(include_bytes!("../testdata/signed_tx.bin"));
    let many = vec![include_bytes!("../testdata/signed_tx.bin").to_vec(); 8];
    let _ = recover_parallel(&many);
}

fn recover_address_from_prehash(sig_hash: B256, sig_bytes: &[u8; 65]) -> Option<Address> {
    let v = if sig_bytes[64] >= 27 {
        sig_bytes[64] - 27
    } else {
        sig_bytes[64]
    };
    let rec_id = RecoveryId::from_i32(i32::from(v & 1)).ok()?;
    let rec_sig = RecoverableSignature::from_compact(&sig_bytes[..64], rec_id).ok()?;
    let msg = Message::from_digest_slice(sig_hash.as_slice()).ok()?;
    let pubkey = SECP256K1.recover_ecdsa(&msg, &rec_sig).ok()?;
    let uncompressed = pubkey.serialize_uncompressed();
    let hash = keccak256(&uncompressed[1..]);
    Some(Address::from_slice(&hash[12..]))
}

fn recover_native(envelope: &TxEnvelope) -> Option<Address> {
    let (sig_hash, sig) = match envelope {
        TxEnvelope::Legacy(tx) => (tx.tx().signature_hash(), tx.signature()),
        TxEnvelope::Eip2930(tx) => (tx.tx().signature_hash(), tx.signature()),
        TxEnvelope::Eip1559(tx) => (tx.tx().signature_hash(), tx.signature()),
        other => return other.recover_signer().ok(),
    };

    recover_address_from_prehash(sig_hash, &sig.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::collect_signed_payloads;
    use alloy::consensus::{TxEip1559, TxEip2930, TxEnvelope, TxLegacy};
    use alloy::eips::eip2718::{Decodable2718, Encodable2718};
    use alloy::primitives::{address, TxKind};
    use alloy::signers::local::PrivateKeySigner;
    use alloy::signers::SignerSync;
    use secp256k1::{PublicKey, SecretKey};

    const GOLDEN: Address = address!("668698b46a4bcd1c7396646c7bd628a6ed864f8d");
    const ANVIL_0: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

    fn signer() -> PrivateKeySigner {
        ANVIL_0.parse().unwrap()
    }

    fn raw_1559(to: TxKind, input: Vec<u8>) -> Vec<u8> {
        let tx = TxEip1559 {
            chain_id: 4663,
            nonce: 7,
            gas_limit: 400_000,
            max_fee_per_gas: 1_000_000_000,
            max_priority_fee_per_gas: 0,
            to,
            value: U256::from(5u64),
            access_list: Default::default(),
            input: input.into(),
        };
        let sig = signer().sign_hash_sync(&tx.signature_hash()).unwrap();
        let mut out = Vec::new();
        TxEnvelope::Eip1559(tx.into_signed(sig)).encode_2718(&mut out);
        out
    }

    fn raw_2930(to: TxKind, input: Vec<u8>) -> Vec<u8> {
        let tx = TxEip2930 {
            chain_id: 4663,
            nonce: 7,
            gas_price: 1_000_000_000,
            gas_limit: 400_000,
            to,
            value: U256::ZERO,
            access_list: Default::default(),
            input: input.into(),
        };
        let sig = signer().sign_hash_sync(&tx.signature_hash()).unwrap();
        let mut out = Vec::new();
        TxEnvelope::Eip2930(tx.into_signed(sig)).encode_2718(&mut out);
        out
    }

    fn raw_legacy(to: TxKind, input: Vec<u8>) -> Vec<u8> {
        let tx = TxLegacy {
            chain_id: Some(4663),
            nonce: 7,
            gas_price: 1_000_000_000,
            gas_limit: 400_000,
            to,
            value: U256::ZERO,
            input: input.into(),
        };
        let sig = signer().sign_hash_sync(&tx.signature_hash()).unwrap();
        let mut out = Vec::new();
        TxEnvelope::Legacy(tx.into_signed(sig)).encode_2718(&mut out);
        out
    }

    #[test]
    fn fast_peek_equals_slow_peek_on_every_batch_payload() {
        let mut payloads = collect_signed_payloads(include_bytes!("../testdata/l2_batch.bin"));
        payloads.push(include_bytes!("../testdata/signed_tx.bin").to_vec());
        assert!(payloads.len() > 1);
        for raw in &payloads {
            let fast = peek_call_fast(raw).expect("real Nitro payloads must take the fast path");
            assert_eq!(fast, peek_call_slow(raw));
            assert_eq!(peek_call(raw), peek_call_slow(raw));
        }
    }

    #[test]
    fn fast_peek_handles_every_envelope_shape() {
        let to = Address::repeat_byte(0x42);
        let sel = vec![0xde, 0xad, 0xbe, 0xef, 0x01, 0x02];
        let long_data: Vec<u8> = (0..300u32).map(|i| i as u8).collect(); // long-string header
        let cases: Vec<Vec<u8>> = vec![
            raw_1559(TxKind::Call(to), sel.clone()),
            raw_1559(TxKind::Call(to), long_data.clone()),
            raw_1559(TxKind::Call(to), vec![0xaa, 0xbb]), // shorter than a selector → zeros
            raw_1559(TxKind::Call(to), vec![]),
            raw_1559(TxKind::Create, sel.clone()),
            raw_2930(TxKind::Call(to), sel.clone()),
            raw_2930(TxKind::Create, long_data.clone()),
            raw_legacy(TxKind::Call(to), sel.clone()),
            raw_legacy(TxKind::Call(to), long_data),
            raw_legacy(TxKind::Create, vec![]),
        ];
        for raw in &cases {
            let fast = peek_call_fast(raw).expect("generated envelopes must take the fast path");
            assert_eq!(
                fast,
                peek_call_slow(raw),
                "raw {}",
                alloy::primitives::hex::encode(raw)
            );
            assert_eq!(peek_call(raw), peek_call_slow(raw));
        }
        // Rule check made explicit: 2-byte data → selector all zeros, like today.
        assert_eq!(peek_call(&cases[2]), Some((to, [0u8; 4])));
        assert_eq!(peek_call(&cases[4]), None);
    }

    #[test]
    fn fast_peek_falls_back_on_junk() {
        // Not a tx at all.
        assert_eq!(peek_call_fast(&[0xff, 0x00]), Err(()));
        assert_eq!(peek_call(&[0xff, 0x00]), None);
        // Truncated 1559 list: header promises more than is there.
        let good = raw_1559(TxKind::Call(Address::repeat_byte(0x42)), vec![1, 2, 3, 4]);
        let cut = &good[..good.len() / 2];
        assert_eq!(peek_call_fast(cut), Err(()));
        assert_eq!(peek_call(cut), peek_call_slow(cut));
        // `to` of a wrong length → not understood, defer to the slow path.
        let mut odd_to = raw_1559(TxKind::Call(Address::repeat_byte(0x42)), vec![1, 2, 3, 4]);
        // find the 0x94 (20-byte string header) that precedes the address, shrink to 19 bytes
        let pos = odd_to
            .windows(21)
            .position(|w| w[0] == 0x94 && w[1..] == [0x42; 20])
            .expect("address item");
        odd_to[pos] = 0x93;
        odd_to.remove(pos + 20);
        assert_eq!(peek_call_fast(&odd_to), Err(()));
        assert_eq!(peek_call(&odd_to), peek_call_slow(&odd_to));
        // Empty input.
        assert_eq!(peek_call_fast(&[]), Err(()));
        assert_eq!(peek_call(&[]), None);
    }
    const SECP256K1_ORDER: [u8; 32] = [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xfe, 0xba, 0xae, 0xdc, 0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36,
        0x41, 0x41,
    ];

    #[test]
    fn signed_tx_fixture_recovers_desk_golden_sender() {
        let raw = include_bytes!("../testdata/signed_tx.bin");
        let tx = recover_one(raw).expect("recover fixture");
        assert_eq!(tx.from, GOLDEN);
        assert_ne!(tx.tx_hash, B256::ZERO);
        assert!(!tx.input.is_empty());
        assert_eq!(tx.value, U256::from(5_000_000_000_000_000u64));
        assert!(tx.to.is_some());
        let env = TxEnvelope::decode_2718(&mut &raw[..]).unwrap();
        assert_eq!(tx.from, env.recover_signer().unwrap());
        assert_eq!(tx.tx_hash, *env.tx_hash());
    }

    #[test]
    fn parallel_batch_recovers_every_sender() {
        let raw = include_bytes!("../testdata/l2_batch.bin");
        let payloads = collect_signed_payloads(raw);
        let txs = recover_parallel(&payloads);
        assert_eq!(txs.len(), payloads.len());
        for tx in &txs {
            assert_ne!(tx.from, Address::ZERO);
            assert_ne!(tx.tx_hash, B256::ZERO);
        }
        assert_eq!(txs[0].from, GOLDEN);
    }

    #[test]
    fn high_s_signature_recovers_with_encoded_parity() {
        let secret_key =
            SecretKey::from_slice(&[0x11; 32]).expect("32-byte deterministic secret key");
        let msg_hash = keccak256(b"high-s recovery regression");
        let msg = Message::from_digest_slice(msg_hash.as_slice()).expect("32-byte digest");
        let signed = SECP256K1.sign_ecdsa_recoverable(&msg, &secret_key);
        let (rec_id, compact) = signed.serialize_compact();

        let curve_order = U256::from_be_slice(&SECP256K1_ORDER);
        let low_s = U256::from_be_slice(&compact[32..]);
        let high_s = curve_order - low_s;
        let mut encoded_high_s = [0u8; 65];
        encoded_high_s[..32].copy_from_slice(&compact[..32]);
        encoded_high_s[32..64].copy_from_slice(&high_s.to_be_bytes::<32>());
        encoded_high_s[64] = (u8::try_from(rec_id.to_i32()).expect("recovery id fits") ^ 1) & 1;

        let expected = address_from_pubkey(&PublicKey::from_secret_key(SECP256K1, &secret_key));
        assert_eq!(
            recover_address_from_prehash(msg_hash, &encoded_high_s),
            Some(expected)
        );
        assert_ne!(
            recover_address_with_normalized_s(msg_hash, &encoded_high_s),
            Some(expected)
        );
    }

    #[test]
    fn peek_call_matches_full_recovery_without_the_signature() {
        let raw = include_bytes!("../testdata/signed_tx.bin");
        let full = recover_one(raw).unwrap();
        let (to, sel) = peek_call(raw).unwrap();
        assert_eq!(Some(to), full.to);
        assert_eq!(&sel[..], &full.input[..4]);
        assert!(peek_call(&[0xff, 0x00]).is_none());
    }

    #[test]
    fn router_bound_recovery_only_pays_for_claimed_payloads() {
        let raw = include_bytes!("../testdata/l2_batch.bin");
        let payloads = collect_signed_payloads(raw);
        assert!(payloads.len() > 1);
        let (want_to, want_sel) = peek_call(&payloads[0]).unwrap();
        let hits = recover_router_bound(&payloads, &|to, sel| to == want_to && sel == want_sel);
        assert!(!hits.is_empty());
        assert!(hits.len() <= payloads.len());
        assert!(hits.iter().all(|t| t.to == Some(want_to)));
        assert_eq!(hits[0].from, GOLDEN);
        let none = recover_router_bound(&payloads, &|_, _| false);
        assert!(none.is_empty());
    }

    #[test]
    fn recover_claimed_matches_serial_in_block_order() {
        let raw = include_bytes!("../testdata/l2_batch.bin");
        let payloads = collect_signed_payloads(raw);
        assert!(payloads.len() >= PAR_MIN_CLAIMED, "fixture must take the parallel arm");
        let refs: Vec<&[u8]> = payloads.iter().map(|p| p.as_slice()).collect();
        let serial: Vec<RecoveredTx> = refs.iter().filter_map(|r| recover_one(r)).collect();
        assert_eq!(serial.len(), payloads.len());
        // Parallel arm: same senders, same order.
        assert_eq!(recover_claimed(&refs), serial);
        // Serial arm (below the threshold): same result.
        let small = &refs[..PAR_MIN_CLAIMED - 1];
        assert_eq!(recover_claimed(small), serial[..PAR_MIN_CLAIMED - 1].to_vec());
        assert!(recover_claimed(&[]).is_empty());
        // Undecodable payloads drop out without shifting the rest.
        let mut with_junk: Vec<&[u8]> = vec![&[0xff, 0x00]];
        with_junk.extend(refs.iter().copied());
        assert_eq!(recover_claimed(&with_junk), serial);
    }

    #[test]
    fn undecodable_payload_is_skipped_not_panicked() {
        assert!(recover_one(&[0xff, 0x00]).is_none());
        let out = recover_parallel(&[
            vec![0xff, 0x00],
            include_bytes!("../testdata/signed_tx.bin").to_vec(),
        ]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].from, GOLDEN);
    }

    #[test]
    fn signed_hash_matches_recover_one_without_ecdsa() {
        let raw = include_bytes!("../testdata/signed_tx.bin");
        assert_eq!(signed_hash(raw), Some(recover_one(raw).unwrap().tx_hash));
        let start = include_str!("recover.rs")
            .find("pub fn signed_hash")
            .expect("signed_hash");
        let body = &include_str!("recover.rs")[start..];
        let end = body[16..]
            .find("pub fn ")
            .expect("next fn after signed_hash");
        let body = &body[..16 + end];
        assert!(body.contains("tx_hash"));
        assert!(!body.contains("recover_native"));
    }

    #[test]
    fn split_claimed_preserves_order_and_leaves_unclaimed() {
        let payloads = vec![
            vec![0xff, 0x00],
            include_bytes!("../testdata/signed_tx.bin").to_vec(),
        ];
        let (claimed, leftover) = split_claimed(&payloads, &|_, _| true);
        assert_eq!(claimed.len(), 1);
        assert_eq!(leftover.len(), 1);
        assert_eq!(claimed[0], payloads[1].as_slice());
        assert_eq!(leftover[0], payloads[0].as_slice());
    }

    fn address_from_pubkey(pubkey: &PublicKey) -> Address {
        let uncompressed = pubkey.serialize_uncompressed();
        let hash = keccak256(&uncompressed[1..]);
        Address::from_slice(&hash[12..])
    }

    fn recover_address_with_normalized_s(sig_hash: B256, sig_bytes: &[u8; 65]) -> Option<Address> {
        let order = U256::from_be_slice(&SECP256K1_ORDER);
        let half_order = order >> 1;
        let s = U256::from_be_slice(&sig_bytes[32..64]);
        let mut normalized = *sig_bytes;
        if s > half_order {
            normalized[32..64].copy_from_slice(&(order - s).to_be_bytes::<32>());
        }
        recover_address_from_prehash(sig_hash, &normalized)
    }
}
