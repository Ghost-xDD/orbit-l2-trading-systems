use alloy::primitives::{Address, Bytes, LogData, B256, U256};
use alloy::rpc::types::Log;
use instant_sniper::detect::{decode_initialize_log, looks_like_instant};
use instant_sniper::feed::FeedTx;

fn addr(n: u8) -> Address {
    Address::from([n; 20])
}

fn feed_tx(to: Option<Address>, input: Vec<u8>) -> FeedTx {
    FeedTx {
        tx_hash: B256::from([0x11; 32]),
        from: addr(0x22),
        to,
        input: Bytes::from(input),
        value: U256::ZERO,
    }
}

#[test]
fn fingerprint_matches_direct_launcher_calls_first() {
    let launcher = addr(0x33);
    let strategy = addr(0x44);
    let tx = feed_tx(Some(launcher), vec![0xde, 0xad, 0xbe, 0xef]);
    assert!(looks_like_instant(&tx, launcher, strategy));
}

#[test]
fn fingerprint_matches_create_tx_when_strategy_bytes_are_embedded() {
    let launcher = addr(0x33);
    let strategy = addr(0x44);
    let mut input = vec![0xca, 0xfe, 0xba, 0xbe];
    input.extend_from_slice(strategy.as_slice());
    let tx = feed_tx(None, input);
    assert!(looks_like_instant(&tx, launcher, strategy));
}

#[test]
fn fingerprint_matches_create_tx_when_launcher_bytes_are_embedded() {
    let launcher = addr(0x33);
    let strategy = addr(0x44);
    let mut input = vec![0xca, 0xfe, 0xba, 0xbe];
    input.extend_from_slice(launcher.as_slice());
    let tx = feed_tx(None, input);
    assert!(looks_like_instant(&tx, launcher, strategy));
}

#[test]
fn fingerprint_rejects_unrelated_transactions() {
    let launcher = addr(0x33);
    let strategy = addr(0x44);
    let tx = feed_tx(Some(addr(0x55)), vec![0x01, 0x02, 0x03, 0x04]);
    assert!(!looks_like_instant(&tx, launcher, strategy));
}

#[test]
fn fingerprint_rejects_non_create_tx_with_embedded_launcher_bytes() {
    let launcher = addr(0x33);
    let strategy = addr(0x44);
    let mut input = vec![0x01, 0x02, 0x03, 0x04];
    input.extend_from_slice(launcher.as_slice());
    let tx = feed_tx(Some(addr(0x55)), input);
    assert!(!looks_like_instant(&tx, launcher, strategy));
}

#[test]
fn fingerprint_rejects_non_create_tx_with_embedded_strategy_bytes() {
    let launcher = addr(0x33);
    let strategy = addr(0x44);
    let mut input = vec![0x01, 0x02, 0x03, 0x04];
    input.extend_from_slice(strategy.as_slice());
    let tx = feed_tx(Some(addr(0x55)), input);
    assert!(!looks_like_instant(&tx, launcher, strategy));
}

fn initialize_log() -> Log {
    let topic0: B256 = "0xdd466e674ea557f56295e2d0218a125ea4b4f0f6f3307b95f85e6110838d6438"
        .parse()
        .unwrap();
    let pool_id: B256 = "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03"
        .parse()
        .unwrap();
    let currency0 = Address::ZERO.into_word();
    let currency1: Address = "0xf12d7850fdfacb3aef433b96a76774a62353cccc"
        .parse()
        .unwrap();
    let data_hex = "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000c800000000000000000000000031200554eca1eff6d130dbec7975afa1234b60cc0000000000000000000000000000000000001936f8e4f6352b28000000000000000000000000000000000000000000000000000000000000000000000002ad64";
    let data = hex::decode(data_hex).unwrap();
    Log {
        inner: alloy::primitives::Log {
            address: addr(0x66),
            data: LogData::new_unchecked(
                vec![topic0, pool_id, currency0, currency1.into_word()],
                Bytes::from(data),
            ),
        },
        ..Default::default()
    }
}

#[test]
fn decode_initialize_log_extracts_pool_key_fields() {
    let (pool_id, key) = decode_initialize_log(&initialize_log()).expect("initialize log");
    assert_eq!(
        pool_id,
        "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03"
            .parse::<B256>()
            .unwrap()
    );
    assert_eq!(key.currency0, Address::ZERO);
    assert_eq!(
        key.currency1,
        "0xf12d7850fdfacb3aef433b96a76774a62353cccc"
            .parse::<Address>()
            .unwrap()
    );
    assert_eq!(key.fee, 0);
    assert_eq!(key.tick_spacing, 200);
    assert_eq!(
        key.hooks,
        "0x31200554eca1eff6d130dbec7975afa1234b60cc"
            .parse::<Address>()
            .unwrap()
    );
}
