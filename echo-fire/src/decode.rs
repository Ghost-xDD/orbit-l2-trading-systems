use tiny_keccak::{Hasher, Keccak};

pub const POOL_MANAGER: [u8; 20] = addr("8366a39cc670b4001a1121b8f6a443a643e40951");
pub const PONS_HOOK: [u8; 20] = addr("e5e702641ea86f4ae6cc3cdaed2b886f976be044");

pub struct Log {
    pub address: [u8; 20],
    pub topics: Vec<[u8; 32]>,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolKey {
    pub id: [u8; 32],
    pub currency0: [u8; 20],
    pub currency1: [u8; 20],
    pub hooks: [u8; 20],
    pub fee: u32,
    pub tick_spacing: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leg {
    Buy { quote_raw: u128 },
    Sell { quote_raw: u128 },
}

pub fn initialize_topic() -> [u8; 32] {
    keccak(b"Initialize(bytes32,address,address,uint24,int24,address,uint160,int24)")
}

pub fn pool_registered_topic() -> [u8; 32] {
    hex32("01bf263a1db1652580721573296e1a1fa70b3d4c87f61d02a69c4e1109d2d573")
}

/// `PoolRegistered` on the Pons hook. Topic1 is the pool id. Data is memecoin, quote, creator.
pub fn read_pool_registered(log: &Log) -> Option<[u8; 32]> {
    if log.address != PONS_HOOK || log.topics.first() != Some(&pool_registered_topic()) {
        return None;
    }
    log.topics.get(1).copied()
}

pub fn swap_topic() -> [u8; 32] {
    hex32("40e9cecb9f5f1f1c5b9c97dec2917b7ee92e57ba5563708daca94dd84ad7112f")
}

pub fn read_initialize(log: &Log) -> Option<PoolKey> {
    if log.address != POOL_MANAGER || log.topics.first() != Some(&initialize_topic()) {
        return None;
    }
    if log.topics.len() < 4 || log.data.len() < 32 * 5 {
        return None;
    }
    Some(PoolKey {
        id: log.topics[1],
        currency0: addr_word(log.topics[2]),
        currency1: addr_word(log.topics[3]),
        hooks: addr_word(word(&log.data, 2)?),
        fee: u24(&word(&log.data, 0)?),
        tick_spacing: i24(&word(&log.data, 1)?),
    })
}

/// Pool delta for the quote currency. Positive means the pool received quote, which is a buy of the token.
pub fn read_swap(log: &Log, pool: &PoolKey, quote_is_0: bool) -> Option<Leg> {
    if log.address != POOL_MANAGER || log.topics.first() != Some(&swap_topic()) {
        return None;
    }
    if log.topics.get(1) != Some(&pool.id) || log.data.len() < 64 {
        return None;
    }
    let amount0 = i256(&word(&log.data, 0)?);
    let amount1 = i256(&word(&log.data, 1)?);
    let quote = if quote_is_0 { amount0 } else { amount1 };
    let raw = quote.unsigned_abs();
    if quote > 0 {
        Some(Leg::Buy { quote_raw: raw })
    } else if quote < 0 {
        Some(Leg::Sell { quote_raw: raw })
    } else {
        None
    }
}

/// Quote paid per token from the Swap log's `sqrtPriceX96`. The same raw ratio
/// is enough for a markout; decimals cancel when one price is divided by another.
pub fn quote_per_token(data: &[u8], quote_is_0: bool) -> Option<f64> {
    let word = data.get(64..96)?;
    let sqrt = word_f64(word) / 2f64.powi(96);
    if sqrt == 0.0 {
        return None;
    }
    let token1_per_0 = sqrt * sqrt;
    if token1_per_0 == 0.0 {
        return None;
    }
    Some(if quote_is_0 {
        1.0 / token1_per_0
    } else {
        token1_per_0
    })
}

fn word_f64(word: &[u8]) -> f64 {
    let mut acc = 0.0f64;
    for byte in word {
        acc = acc * 256.0 + f64::from(*byte);
    }
    acc
}

pub fn quote_is_currency0(pool: &PoolKey, quotes: &[[u8; 20]]) -> Option<bool> {
    if quotes.contains(&pool.currency0) {
        Some(true)
    } else if quotes.contains(&pool.currency1) {
        Some(false)
    } else {
        None
    }
}

fn keccak(bytes: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut hasher = Keccak::v256();
    hasher.update(bytes);
    hasher.finalize(&mut out);
    out
}

fn word(data: &[u8], index: usize) -> Option<[u8; 32]> {
    let start = index * 32;
    data.get(start..start + 32)?.try_into().ok()
}

fn u24(word: &[u8; 32]) -> u32 {
    u32::from_be_bytes([0, word[29], word[30], word[31]])
}

fn i24(word: &[u8; 32]) -> i32 {
    let raw = i32::from_be_bytes([0, word[29], word[30], word[31]]);
    if word[29] & 0x80 != 0 {
        raw | !0x00ff_ffff
    } else {
        raw
    }
}

fn addr_word(word: [u8; 32]) -> [u8; 20] {
    let mut out = [0u8; 20];
    out.copy_from_slice(&word[12..]);
    out
}

fn i256(word: &[u8; 32]) -> i128 {
    let mut raw = [0u8; 16];
    raw.copy_from_slice(&word[16..]);
    i128::from_be_bytes(raw)
}

const fn addr(hex: &str) -> [u8; 20] {
    let b = hex.as_bytes();
    let mut out = [0u8; 20];
    let mut i = 0;
    while i < 20 {
        out[i] = hex_byte(b[i * 2], b[i * 2 + 1]);
        i += 1;
    }
    out
}

const fn hex32(hex: &str) -> [u8; 32] {
    let b = hex.as_bytes();
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = hex_byte(b[i * 2], b[i * 2 + 1]);
        i += 1;
    }
    out
}

const fn hex_byte(hi: u8, lo: u8) -> u8 {
    (hex_nibble(hi) << 4) | hex_nibble(lo)
}

const fn hex_nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => 0,
    }
}

pub fn hex_addr(bytes: &[u8; 20]) -> String {
    format!("0x{}", hex_encode(bytes))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word_addr(a: [u8; 20]) -> [u8; 32] {
        let mut w = [0u8; 32];
        w[12..].copy_from_slice(&a);
        w
    }

    fn word_i128(n: i128) -> [u8; 32] {
        let mut w = if n < 0 { [0xff; 32] } else { [0u8; 32] };
        w[16..].copy_from_slice(&n.to_be_bytes());
        w
    }

    #[test]
    fn initialize_keeps_a_pons_hook() {
        let id = [7u8; 32];
        let quote = addr("5fc5360d0400a0fd4f2af552add042d716f1d168");
        let token = addr("c0d6457c16cc70d6790dd43521c899c87ce02f35");
        let mut data = vec![0u8; 32 * 5];
        data[63] = 200;
        data[64..96].copy_from_slice(&word_addr(PONS_HOOK));
        let log = Log {
            address: POOL_MANAGER,
            topics: vec![initialize_topic(), id, word_addr(quote), word_addr(token)],
            data,
        };
        let key = read_initialize(&log).unwrap();
        assert_eq!(key.hooks, PONS_HOOK);
        assert_eq!(key.fee, 0);
        assert_eq!(key.tick_spacing, 200);
        assert_eq!(key.currency0, quote);
        assert!(quote_is_currency0(&key, &[quote]).unwrap());
    }

    #[test]
    fn positive_quote_delta_is_a_buy() {
        let id = [7u8; 32];
        let pool = PoolKey {
            id,
            currency0: [1u8; 20],
            currency1: [2u8; 20],
            hooks: PONS_HOOK,
            fee: 0,
            tick_spacing: 200,
        };
        let mut data = vec![0u8; 64];
        data[..32].copy_from_slice(&word_i128(600));
        data[32..64].copy_from_slice(&word_i128(-1));
        let log = Log {
            address: POOL_MANAGER,
            topics: vec![swap_topic(), id],
            data,
        };
        assert_eq!(
            read_swap(&log, &pool, true),
            Some(Leg::Buy { quote_raw: 600 })
        );
    }
}
