use crate::detect::addr;
use crate::feed::FeedTx;
use alloy::primitives::{Address, U256};

/// SwapRouter02 `exactInputSingle` — pinned to f208 buy 0x5f4fc48a…423d.
pub const EXACT_INPUT_SINGLE: [u8; 4] = [0x04, 0xe4, 0x5a, 0xaf];
pub const ROUTER: &str = "0xcaf681a66d020601342297493863e78c959e5cb2";
pub const WETH: &str = "0x0bd7d308f8e1639fab988df18a8011f41eacad73";
pub const FAT_COPY_WEI: u128 = 3_000_000_000_000_000_000;
pub const CALLBACK_COPY_MIN_WEI: u128 = 1_900_000_000_000_000_000; // 1.90 ETH

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExactInputSingle {
    pub token_in: Address,
    pub token_out: Address,
    pub fee: u32,
    pub recipient: Address,
    pub amount_in: U256,
    pub amount_out_minimum: U256,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopySignal {
    pub leader: Address,
    pub token: Address,
    pub fee: u32,
    pub amount_in: U256,
    pub tx_hash: alloy::primitives::B256,
}

pub fn decode_exact_input_single(input: &[u8]) -> Option<ExactInputSingle> {
    if input.len() < 4 + 32 * 7 {
        return None;
    }
    if input[0..4] != EXACT_INPUT_SINGLE {
        return None;
    }
    let word = |i: usize| &input[4 + i * 32..4 + (i + 1) * 32];
    Some(ExactInputSingle {
        token_in: Address::from_slice(&word(0)[12..]),
        token_out: Address::from_slice(&word(1)[12..]),
        fee: u32::from_be_bytes(word(2)[28..32].try_into().ok()?),
        recipient: Address::from_slice(&word(3)[12..]),
        amount_in: U256::from_be_slice(word(4)),
        amount_out_minimum: U256::from_be_slice(word(5)),
    })
}

pub fn looks_like_copy(
    tx: &FeedTx,
    weth: Address,
    router: Address,
    min_wei: u128,
) -> Option<CopySignal> {
    if tx.to != Some(router) {
        return None;
    }
    let decoded = decode_exact_input_single(tx.input.as_ref())?;
    let amount = if !tx.value.is_zero() {
        tx.value
    } else {
        decoded.amount_in
    };
    if amount < U256::from(min_wei) {
        return None;
    }
    let token = if decoded.token_out != weth {
        decoded.token_out
    } else if decoded.token_in != weth {
        decoded.token_in
    } else {
        return None;
    };
    Some(CopySignal {
        leader: tx.from,
        token,
        fee: decoded.fee,
        amount_in: amount,
        tx_hash: tx.tx_hash,
    })
}

pub fn looks_like_fat_copy(tx: &FeedTx, weth: Address, router: Address) -> Option<CopySignal> {
    looks_like_copy(tx, weth, router, FAT_COPY_WEI)
}

pub fn router() -> Address {
    addr(ROUTER)
}

pub fn weth() -> Address {
    addr(WETH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{Bytes, B256};

    const F208_INPUT: &str = "04e45aaf0000000000000000000000000bd7d308f8e1639fab988df18a8011f41eacad730000000000000000000000005f05c15877ce1968e8be1b9af4516363332ed37a0000000000000000000000000000000000000000000000000000000000002710000000000000000000000000f2081e1d5e657d63f913f2dfea597a348d4ac23900000000000000000000000000000000000000000000000033590a6584f20000000000000000000000000000000000000000000001a69e244ff21d8292c545f60000000000000000000000000000000000000000000000000000000000000000";

    fn f208_input() -> Bytes {
        Bytes::from(hex::decode(F208_INPUT).unwrap())
    }

    #[test]
    fn decodes_f208_swaprouter02_buy() {
        let d = decode_exact_input_single(&f208_input()).unwrap();
        assert_eq!(d.token_in, weth());
        assert_eq!(
            d.token_out,
            addr("0x5f05c15877ce1968e8be1b9af4516363332ed37a")
        );
        assert_eq!(d.fee, 10_000);
        assert_eq!(
            d.recipient,
            addr("0xf2081e1d5e657d63f913f2dfea597a348d4ac239")
        );
        assert_eq!(d.amount_in, U256::from(3_700_000_000_000_000_000u128));
    }

    #[test]
    fn fat_copy_requires_router_and_three_eth() {
        let leader = addr("0xf2081e1d5e657d63f913f2dfea597a348d4ac239");
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: leader,
            to: Some(router()),
            input: f208_input(),
            value: U256::from(3_700_000_000_000_000_000u128),
        };
        let sig = looks_like_fat_copy(&tx, weth(), router()).unwrap();
        assert_eq!(sig.leader, leader);
        assert_eq!(sig.fee, 10_000);

        let mut small = tx.clone();
        small.value = U256::from(5_000_000_000_000_000u128);
        let mut input = f208_input().to_vec();
        input[4 + 4 * 32 + 24..4 + 5 * 32].fill(0);
        input[4 + 4 * 32 + 31] = 1;
        small.input = Bytes::from(input);
        small.value = U256::from(1u64);
        assert!(looks_like_fat_copy(&small, weth(), router()).is_none());
    }

    #[test]
    fn callback_copy_min_accepts_one_ninety() {
        let leader = addr("0xf2081e1d5e657d63f913f2dfea597a348d4ac239");
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: leader,
            to: Some(router()),
            input: f208_input(),
            value: U256::from(CALLBACK_COPY_MIN_WEI),
        };
        let sig = looks_like_copy(&tx, weth(), router(), CALLBACK_COPY_MIN_WEI).unwrap();
        assert_eq!(sig.leader, leader);
        assert_eq!(sig.amount_in, U256::from(CALLBACK_COPY_MIN_WEI));
        assert!(looks_like_fat_copy(&tx, weth(), router()).is_none());
    }

    #[test]
    fn callback_copy_min_rejects_one_eighty_nine() {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: addr("0xf2081e1d5e657d63f913f2dfea597a348d4ac239"),
            to: Some(router()),
            input: f208_input(),
            value: U256::from(1_890_000_000_000_000_000u128),
        };
        assert!(looks_like_copy(&tx, weth(), router(), CALLBACK_COPY_MIN_WEI).is_none());
    }

    #[test]
    fn ignores_wrong_router() {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: addr("0xf2081e1d5e657d63f913f2dfea597a348d4ac239"),
            to: Some(addr("0x1111111111111111111111111111111111111111")),
            input: f208_input(),
            value: U256::from(3_700_000_000_000_000_000u128),
        };
        assert!(looks_like_fat_copy(&tx, weth(), router()).is_none());
    }
}
