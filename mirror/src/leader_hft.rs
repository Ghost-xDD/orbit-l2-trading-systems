//! Roster pins for HFT KOLs. The 30d census lives in coverage.rs.
use crate::replay::load_roster;
use crate::types::ExitMode;
use alloy::primitives::{address, Address, U256};
use std::path::Path;

const D20: Address = address!("d20dd65c55188862eaa022009102d2438a8691d6");
const L4D96: Address = address!("4d9644d05fe2123b4eafa8d7fd31b0ea430726f3");
const L2FD1: Address = address!("2fd1887e5d99014cb0b8884f06560ed20d65003d");

#[test]
fn roster_hft_ohio_pin() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/roster_hft_ohio.json");
    let r = load_roster(Some(&p)).unwrap();
    let d20 = r.get(D20).unwrap();
    assert_eq!(d20.exit_mode, ExitMode::Packed);
    assert_eq!(
        d20.size_by_asset.get(&Address::ZERO).copied(),
        Some(U256::from(2_100_000_000_000_000u64))
    );
    assert!(r.get(L4D96).unwrap().size_by_asset.is_empty());
    assert!(r.get(L2FD1).unwrap().size_by_asset.is_empty());
    assert!(r
        .get(address!("694F2e194929Ac94eB379368eb6f4CD7452994A0"))
        .is_none());
}
