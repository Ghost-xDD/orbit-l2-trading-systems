// alloy-consensus 0.3 `into_signed` still takes the pre-0.8.15 `Signature`/`Parity`
// pair; `PrimitiveSignature` cannot be handed to it without a conversion.
#![allow(deprecated)]
use alloy::consensus::{SignableTransaction, TxEip1559, TxEip7702, TxEnvelope};
use alloy::eips::eip7702::Authorization;
use alloy::eips::eip2718::{Decodable2718, Encodable2718};
use alloy::primitives::{Address, Bytes, Parity, Signature, TxKind, B256, U256};
use alloy::signers::local::PrivateKeySigner;
use alloy::signers::SignerSync;
use secp256k1::{Message, SecretKey, SECP256K1};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::types::{Call, Route};

pub const CHAIN_ID: u64 = 4663;
pub const FEE_FLOOR_WEI: u128 = 1_000_000_000;

static BASE_FEE_WEI: AtomicU64 = AtomicU64::new(0);
static EOA_WEI: AtomicU64 = AtomicU64::new(0);

pub fn set_base_fee_wei(wei: u128) {
    BASE_FEE_WEI.store(wei.min(u64::MAX as u128) as u64, Ordering::Relaxed);
}

pub fn set_eoa_wei(wei: U256) {
    let v = u64::try_from(wei).unwrap_or(u64::MAX);
    EOA_WEI.store(v, Ordering::Relaxed);
}

pub fn quoted_max_fee_per_gas(base_fee_wei: u128) -> u128 {
    FEE_FLOOR_WEI.max(base_fee_wei.saturating_mul(9) / 8)
}

fn max_fee_from_base(base_wei: u64) -> Option<u128> {
    if base_wei == 0 {
        None
    } else {
        Some(quoted_max_fee_per_gas(base_wei as u128))
    }
}

pub fn cached_max_fee_per_gas() -> Option<u128> {
    max_fee_from_base(BASE_FEE_WEI.load(Ordering::Relaxed))
}

pub fn signed_max_fee_per_gas(raw: &[u8]) -> Option<u128> {
    use alloy::consensus::Transaction;
    let env = TxEnvelope::decode_2718(&mut &raw[..]).ok()?;
    Some(env.max_fee_per_gas())
}

/// Nonce of a signed raw. The sidecar keys supersession on it.
pub fn signed_nonce(raw: &[u8]) -> Option<u64> {
    use alloy::consensus::Transaction;
    let env = TxEnvelope::decode_2718(&mut &raw[..]).ok()?;
    Some(env.nonce())
}

pub fn eoa_wei_cached() -> u128 {
    EOA_WEI.load(Ordering::Relaxed) as u128
}

pub fn reservation_wei(gas_limit: u128, max_fee: u128) -> u128 {
    gas_limit.saturating_mul(max_fee)
}

pub fn eoa_covers(eoa_wei: u128, gas_limit: u128, max_fee: u128) -> bool {
    eoa_wei >= reservation_wei(gas_limit, max_fee)
}

pub fn sign_dummy(signer: &PrivateKeySigner, nonce: u64, to: Address, gas_limit: u128) -> Vec<u8> {
    let tx = TxEip1559 {
        chain_id: CHAIN_ID,
        nonce,
        gas_limit,
        max_fee_per_gas: FEE_FLOOR_WEI,
        max_priority_fee_per_gas: 0,
        to: TxKind::Call(to),
        value: U256::ZERO,
        access_list: Default::default(),
        input: Bytes::new(),
    };
    let sig = signer
        .sign_hash_sync(&tx.signature_hash())
        .expect("throwaway sign");
    let envelope = TxEnvelope::Eip1559(tx.into_signed(sig));
    let mut out = Vec::new();
    envelope.encode_2718(&mut out);
    out
}

/// Prehash signer seam: the fast backend, or `None` to take the alloy path.
pub(crate) type PrehashSigner = fn(&PrivateKeySigner, B256) -> Option<Signature>;

/// libsecp256k1 (already linked for recovery). RFC6979 nonce + low-s, exactly what
/// alloy's k256 signer produces, so the bytes are identical and 2–3× cheaper.
fn sign_prehash_fast(signer: &PrivateKeySigner, hash: B256) -> Option<Signature> {
    let sk = SecretKey::from_slice(signer.to_bytes().as_slice()).ok()?;
    let msg = Message::from_digest_slice(hash.as_slice()).ok()?;
    let (rec_id, compact) = SECP256K1
        .sign_ecdsa_recoverable(&msg, &sk)
        .serialize_compact();
    Some(Signature::new(
        U256::from_be_slice(&compact[..32]),
        U256::from_be_slice(&compact[32..]),
        Parity::Parity(rec_id.to_i32() == 1),
    ))
}

fn sign_prehash_alloy(signer: &PrivateKeySigner, hash: B256) -> Signature {
    signer.sign_hash_sync(&hash).expect("throwaway sign")
}

fn eip1559_call(nonce: u64, call: &Call, gas_limit: u128, max_fee_per_gas: u128) -> TxEip1559 {
    TxEip1559 {
        chain_id: CHAIN_ID,
        nonce,
        gas_limit,
        max_fee_per_gas,
        max_priority_fee_per_gas: 0,
        to: TxKind::Call(call.to),
        value: call.value,
        access_list: Default::default(),
        input: Bytes::from(call.calldata.clone()),
    }
}

pub(crate) fn sign_call_hashed_with(
    signer: &PrivateKeySigner,
    nonce: u64,
    call: &Call,
    gas_limit: u128,
    max_fee_per_gas: u128,
    fast: PrehashSigner,
) -> (Vec<u8>, B256) {
    let tx = eip1559_call(nonce, call, gas_limit, max_fee_per_gas);
    let hash = tx.signature_hash();
    let sig = fast(signer, hash).unwrap_or_else(|| sign_prehash_alloy(signer, hash));
    let signed = tx.into_signed(sig);
    let tx_hash = *signed.hash();
    let envelope = TxEnvelope::Eip1559(signed);
    let mut out = Vec::new();
    envelope.encode_2718(&mut out);
    (out, tx_hash)
}

/// Signed 2718 bytes plus the tx hash (no re-decode needed for `our_hash`).
pub fn sign_call_hashed(
    signer: &PrivateKeySigner,
    nonce: u64,
    call: &Call,
    gas_limit: u128,
    max_fee_per_gas: u128,
) -> (Vec<u8>, B256) {
    sign_call_hashed_with(signer, nonce, call, gas_limit, max_fee_per_gas, sign_prehash_fast)
}

pub fn sign_call(
    signer: &PrivateKeySigner,
    nonce: u64,
    call: &Call,
    gas_limit: u128,
    max_fee_per_gas: u128,
) -> Vec<u8> {
    sign_call_hashed(signer, nonce, call, gas_limit, max_fee_per_gas).0
}

/// One type-4 transaction that sets the signer's code to `implementation`.
/// The authorization nonce is `tx_nonce + 1` because the chain increments the
/// sender nonce before it applies the authorization. `Address::ZERO` clears the code.
/// Detect does not call this.
pub fn sign_delegation(
    signer: &PrivateKeySigner,
    tx_nonce: u64,
    implementation: Address,
    gas_limit: u128,
    max_fee_per_gas: u128,
) -> Vec<u8> {
    let auth = Authorization {
        chain_id: U256::from(CHAIN_ID),
        address: implementation,
        nonce: tx_nonce + 1,
    };
    let hash = auth.signature_hash();
    let sig = sign_prehash_fast(signer, hash).unwrap_or_else(|| sign_prehash_alloy(signer, hash));
    let tx = TxEip7702 {
        chain_id: CHAIN_ID,
        nonce: tx_nonce,
        gas_limit,
        max_fee_per_gas,
        max_priority_fee_per_gas: 0,
        to: signer.address(),
        value: U256::ZERO,
        access_list: Default::default(),
        authorization_list: vec![auth.into_signed(sig)],
        input: Bytes::new(),
    };
    let tx_hash = tx.signature_hash();
    let envelope = TxEnvelope::Eip7702(tx.into_signed(
        sign_prehash_fast(signer, tx_hash).unwrap_or_else(|| sign_prehash_alloy(signer, tx_hash)),
    ));
    let mut out = Vec::new();
    envelope.encode_2718(&mut out);
    out
}

pub fn gas_limit(route: &Route) -> u128 {
    match route {
        Route::Direct { .. } => 400_000,
        Route::Uniswap(hops) => 600_000 + 500_000 * hops.len() as u128,
        Route::Passthrough { .. } => 3_000_000,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Hop, WETH};
    use alloy::consensus::Transaction;

    const ANVIL_0: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

    #[test]
    fn signed_bytes_recover_to_the_signer_on_chain_4663() {
        let signer: PrivateKeySigner = ANVIL_0.parse().unwrap();
        let to = Address::repeat_byte(0x11);
        let raw = sign_dummy(&signer, 7, to, 21_000);
        assert!(!raw.is_empty());
        let env = TxEnvelope::decode_2718(&mut raw.as_slice()).unwrap();
        assert_eq!(env.recover_signer().unwrap(), signer.address());
        assert_eq!(env.nonce(), 7);
        assert_eq!(env.to().into_to(), Some(to));
        assert_eq!(env.value(), U256::ZERO);
        match &env {
            TxEnvelope::Eip1559(s) => {
                assert_eq!(s.tx().chain_id, CHAIN_ID);
                assert_eq!(s.tx().max_priority_fee_per_gas, 0);
                assert_eq!(s.tx().max_fee_per_gas, FEE_FLOOR_WEI);
                assert_eq!(s.tx().gas_limit, 21_000);
            }
            other => panic!("expected eip1559, got {other:?}"),
        }
    }

    #[test]
    fn sign_call_round_trips_to_calldata_and_value() {
        let signer: PrivateKeySigner = ANVIL_0.parse().unwrap();
        let call = Call {
            to: Address::repeat_byte(0x51),
            value: U256::from(42u64),
            calldata: vec![0xab, 0xcd],
        };
        let raw = sign_call(&signer, 9, &call, 400_000, FEE_FLOOR_WEI);
        let env = TxEnvelope::decode_2718(&mut raw.as_slice()).unwrap();
        assert_eq!(env.recover_signer().unwrap(), signer.address());
        assert_eq!(env.nonce(), 9);
        assert_eq!(env.to().into_to(), Some(call.to));
        assert_eq!(env.value(), U256::from(42u64));
        assert_eq!(&env.input()[..], &call.calldata[..]);
        match &env {
            TxEnvelope::Eip1559(s) => {
                assert_eq!(s.tx().chain_id, CHAIN_ID);
                assert_eq!(s.tx().max_priority_fee_per_gas, 0);
                assert_eq!(s.tx().max_fee_per_gas, FEE_FLOOR_WEI);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn signed_max_fee_per_gas_reads_eip1559_cap() {
        let signer: PrivateKeySigner = ANVIL_0.parse().unwrap();
        let call = Call {
            to: Address::repeat_byte(0x51),
            value: U256::ZERO,
            calldata: vec![0xab],
        };
        let cap = 1_019_902_500u128;
        let raw = sign_call(&signer, 9, &call, 400_000, cap);
        assert_eq!(signed_max_fee_per_gas(&raw), Some(cap));
        assert!(signed_max_fee_per_gas(&[0x02]).is_none());
    }

    #[test]
    fn karma_base_quotes_cap_above_base() {
        let base = 1_140_000_000u128;
        let cap = quoted_max_fee_per_gas(base);
        assert!(cap >= base);
        assert_eq!(cap, base * 9 / 8);
        assert!(cap > FEE_FLOOR_WEI);
    }

    #[test]
    fn two_hop_at_ten_gwei_covers_point_zero_one_six_eth() {
        let gas = 1_600_000u128;
        let fee = 10 * FEE_FLOOR_WEI;
        let need = reservation_wei(gas, fee);
        assert_eq!(need, 16_000_000_000_000_000);
        assert!(eoa_covers(16_000_000_000_000_000, gas, fee));
        assert!(!eoa_covers(15_000_000_000_000_000, gas, fee));
    }

    #[test]
    fn zero_cached_base_is_unknown_fee() {
        assert!(max_fee_from_base(0).is_none());
        assert_eq!(
            max_fee_from_base(1_140_000_000),
            Some(1_140_000_000 * 9 / 8)
        );
    }

    #[test]
    fn two_hop_gas_limit_exceeds_safemoon_burn() {
        let hop = Hop {
            command_type: 1,
            token_in: WETH,
            token_out: Address::repeat_byte(0x11),
            fee: 500,
            tick_spacing: 10,
            hooks: Address::ZERO,
            payer: Address::repeat_byte(0x22),
            pool_manager: Address::ZERO,
            execute_in_phase2: true,
        };
        let route = Route::Uniswap(vec![hop.clone(), hop]);
        assert!(gas_limit(&route) > 1_007_108);
        assert_eq!(
            gas_limit(&Route::Passthrough {
                to: Address::repeat_byte(0x55),
                selector: [0x11, 0x22, 0x33, 0x44],
                candidates: vec![],
            }),
            3_000_000
        );
    }

    fn alloy_reference(
        signer: &PrivateKeySigner,
        nonce: u64,
        call: &Call,
        gas_limit: u128,
        max_fee_per_gas: u128,
    ) -> Vec<u8> {
        // The pre-libsecp implementation, kept verbatim as the oracle.
        let tx = TxEip1559 {
            chain_id: CHAIN_ID,
            nonce,
            gas_limit,
            max_fee_per_gas,
            max_priority_fee_per_gas: 0,
            to: TxKind::Call(call.to),
            value: call.value,
            access_list: Default::default(),
            input: Bytes::from(call.calldata.clone()),
        };
        let sig = signer.sign_hash_sync(&tx.signature_hash()).unwrap();
        let envelope = TxEnvelope::Eip1559(tx.into_signed(sig));
        let mut out = Vec::new();
        envelope.encode_2718(&mut out);
        out
    }

    #[test]
    fn fast_sign_bytes_equal_alloy_signer() {
        let signer: PrivateKeySigner = ANVIL_0.parse().unwrap();
        let elon = include_bytes!("../testdata/e492_elon.bin").to_vec();
        // Deterministic pseudo-random inputs: xorshift, no dev-dependency.
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut cases: Vec<(u64, u128, u128, U256, Vec<u8>)> = vec![
            (0, 400_000, FEE_FLOOR_WEI, U256::ZERO, vec![]),
            (9, 400_000, 1_019_902_500, U256::from(42u64), vec![0xab, 0xcd]),
            (3357, 1_600_000, 10 * FEE_FLOOR_WEI, U256::ZERO, elon.clone()),
        ];
        for _ in 0..200 {
            let n = next();
            let len = (next() % 600) as usize;
            let data: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            cases.push((
                n % 1_000_000,
                200_000 + (next() % 3_000_000) as u128,
                FEE_FLOOR_WEI + (next() % 50_000_000_000) as u128,
                U256::from(next() % 1_000_000_000_000),
                data,
            ));
        }
        for (nonce, gas, fee, value, data) in cases {
            let call = Call {
                to: Address::repeat_byte((nonce % 251) as u8 + 1),
                value,
                calldata: data,
            };
            let want = alloy_reference(&signer, nonce, &call, gas, fee);
            let (got, hash) = sign_call_hashed(&signer, nonce, &call, gas, fee);
            assert_eq!(got, want, "nonce {nonce}: libsecp bytes differ from alloy");
            assert_eq!(Some(hash), crate::recover::signed_hash(&got));
            let env = TxEnvelope::decode_2718(&mut got.as_slice()).unwrap();
            assert_eq!(env.recover_signer().unwrap(), signer.address());
            assert_eq!(sign_call(&signer, nonce, &call, gas, fee), want);
        }
    }

    #[test]
    fn fast_sign_falls_back_when_key_rejected() {
        let signer: PrivateKeySigner = ANVIL_0.parse().unwrap();
        let call = Call {
            to: Address::repeat_byte(0x51),
            value: U256::ZERO,
            calldata: vec![0xab],
        };
        let want = alloy_reference(&signer, 9, &call, 400_000, FEE_FLOOR_WEI);
        let (got, _) =
            sign_call_hashed_with(&signer, 9, &call, 400_000, FEE_FLOOR_WEI, |_, _| None);
        assert_eq!(got, want);
    }

    #[test]
    fn delegation_auth_nonce_is_tx_nonce_plus_one() {
        let signer: PrivateKeySigner = ANVIL_0.parse().unwrap();
        let implementation = Address::repeat_byte(0xD1);
        let raw = sign_delegation(&signer, 400, implementation, 100_000, FEE_FLOOR_WEI);
        let env = TxEnvelope::decode_2718(&mut raw.as_slice()).unwrap();
        match &env {
            TxEnvelope::Eip7702(signed) => {
                let tx = signed.tx();
                assert_eq!(tx.nonce, 400);
                assert_eq!(tx.to, signer.address());
                assert_eq!(tx.value, U256::ZERO);
                assert!(tx.input.is_empty());
                assert_eq!(tx.chain_id, CHAIN_ID);
                assert_eq!(tx.authorization_list.len(), 1);
                let auth = &tx.authorization_list[0];
                assert_eq!(auth.nonce, 401);
                assert_eq!(auth.address, implementation);
                assert_eq!(auth.recover_authority().unwrap(), signer.address());
            }
            other => panic!("expected eip7702, got {other:?}"),
        }
    }

    #[test]
    fn sign_module_source_has_no_rpc() {
        let src = include_str!("sign.rs");
        for needle in [
            concat!("estimate", "Gas"),
            concat!("eth_estimate", "Gas"),
            concat!("Pro", "vider"),
            concat!("req", "west"),
            concat!("get_transaction_", "count"),
            concat!("to", "kio"),
        ] {
            assert!(!src.contains(needle), "sign.rs must not mention {needle}");
        }
    }
}
