use crate::detect::addr;
use crate::detect::desk::{callback_desk_banks, callback_sinks, never_arm};
use crate::detect::drip::{wei_to_eth, DestStatus};
use alloy::primitives::{keccak256, Address, B256, U256};
use std::time::Duration;

pub const CALLBACK_MIN_WEI: u128 = 3_000_000_000_000_000_000; // 3 ETH
pub const CALLBACK_NOTICE_WEI: u128 = 2_000_000_000_000_000_000; // 2 ETH
pub const CALLBACK_FETCH_WEI: u128 = 3_000_000_000_000_000_000; // 3 ETH
pub const CALLBACK_BOUND_WEI: u128 = 12_000_000_000_000_000_000; // 12 ETH
pub const CALLBACK_DRAIN_WEI: u128 = 15_000_000_000_000_000_000; // 15 ETH
pub const CALLBACK_BUY_WETH: f64 = 0.0054;
pub const CALLBACK_RESOLVE_BUDGET: Duration = Duration::from_secs(45);

pub const LEFTOVER_SELECTORS: [[u8; 4]; 3] = [
    [0x72, 0xc5, 0xf7, 0xcd],
    [0x0e, 0xdf, 0x21, 0x20],
    [0x80, 0xb3, 0xe1, 0xf2],
];

pub const LEFTOVER_BATCH_SELECTORS: [[u8; 4]; 4] = [
    [0x72, 0xc5, 0xf7, 0xcd],
    [0x0e, 0xdf, 0x21, 0x20],
    [0x61, 0x13, 0x4f, 0x6a],
    [0x5b, 0x09, 0xdd, 0x47],
];
pub const CALLBACK_TRACE_BUDGET: Duration = Duration::from_secs(8);
pub const CALLBACK_TRACE_ATTEMPTS: u32 = 3;

/// keccak256 of the 3754-byte Instant leftover runtime shared by
/// 0048236e / 519ff29f / 17258d70 / 323ebaf1 / 14a3f4c7 / 25cb8c.
/// Pin with: `cast keccak $(cast code --rpc-url "$RPC" 0x14a3f4c7c2168f9c5dafe6079004b860a9fd18ba)`
/// Leave zero if RPC is unavailable — trio matching still persists tonight's clones.
pub const LEFTOVER_CODEHASH: B256 = B256::ZERO;

pub fn leftover_runtime_codehash(code: &[u8]) -> B256 {
    keccak256(code)
}

pub fn has_leftover_selector_trio(code: &[u8]) -> bool {
    LEFTOVER_SELECTORS
        .iter()
        .all(|sel| code.windows(4).any(|window| window == sel))
}

pub fn looks_like_leftover_code(code: &[u8]) -> bool {
    if code.is_empty() {
        return false;
    }
    (leftover_runtime_codehash(code) == LEFTOVER_CODEHASH && !LEFTOVER_CODEHASH.is_zero())
        || has_leftover_selector_trio(code)
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallbackDecision {
    Arm { to: Address, eth: f64 },
    Skip(&'static str),
}

pub fn sink_323ebaf1() -> Address {
    addr("0x323ebaf19eea93701e1930fbea2f43ca379176cd")
}

pub fn classify_callback(
    from: Address,
    to: Address,
    value: U256,
    sinks: &[Address],
    treasuries: &[Address],
    dest: DestStatus,
    dest_is_contract: bool,
    dest_fresh: bool,
) -> CallbackDecision {
    if !sinks.iter().any(|sink| *sink == from) {
        return CallbackDecision::Skip("not sink");
    }
    if value >= U256::from(CALLBACK_DRAIN_WEI) {
        return CallbackDecision::Skip("drain to bank");
    }
    if value < U256::from(CALLBACK_MIN_WEI) || value >= U256::from(CALLBACK_BOUND_WEI) {
        return CallbackDecision::Skip("outside 3-12 ETH");
    }
    match dest {
        DestStatus::EnabledLeader | DestStatus::DisabledLeader => {
            return CallbackDecision::Skip("already leader");
        }
        DestStatus::Unknown => {}
    }
    if never_arm().contains(&to)
        || sinks.iter().any(|sink| *sink == to)
        || treasuries.iter().any(|treasury| *treasury == to)
    {
        return CallbackDecision::Skip("never-arm destination");
    }
    if dest_is_contract {
        return CallbackDecision::Skip("not eoa");
    }
    if !dest_fresh {
        return CallbackDecision::Skip("not fresh");
    }
    CallbackDecision::Arm {
        to,
        eth: wei_to_eth(value),
    }
}

pub fn classify_callback_drain(
    from_is_callback_leader: bool,
    to: Option<Address>,
    value: U256,
    sinks: &[Address],
) -> bool {
    if !from_is_callback_leader {
        return false;
    }
    let Some(to) = to else {
        return false;
    };
    sinks.iter().any(|sink| *sink == to) && value >= U256::from(CALLBACK_DRAIN_WEI)
}

pub fn should_fetch_callback_internals(
    from: Address,
    to: Option<Address>,
    value: U256,
    sinks: &[Address],
    banks: &[Address],
) -> bool {
    if value < U256::from(CALLBACK_FETCH_WEI) {
        return false;
    }
    let Some(to) = to else {
        return false;
    };
    sinks.iter().any(|sink| *sink == to) || banks.iter().any(|bank| *bank == from)
}

pub fn should_notice_callback_sink(
    from: Address,
    to: Option<Address>,
    value: U256,
    known_rows: &[Address],
    banks: &[Address],
) -> bool {
    if value < U256::from(CALLBACK_NOTICE_WEI) {
        return false;
    }
    let Some(to) = to else {
        return false;
    };
    if known_rows.iter().any(|row| *row == to) {
        return false;
    }
    banks.iter().any(|bank| *bank == from)
}

pub fn should_keep_callback_tx(
    from: Address,
    to: Option<Address>,
    value: U256,
    sinks: &[Address],
    banks: &[Address],
) -> bool {
    should_fetch_callback_internals(from, to, value, sinks, banks)
        || (banks.iter().any(|bank| *bank == from) && value >= U256::from(CALLBACK_NOTICE_WEI))
}

pub fn callback_arm_candidate(
    from: Address,
    to: Address,
    value: U256,
    sinks: &[Address],
    treasuries: &[Address],
    dest: DestStatus,
) -> bool {
    matches!(
        classify_callback(from, to, value, sinks, treasuries, dest, false, true),
        CallbackDecision::Arm { .. }
    )
}

pub fn fail_open_is_contract(ok: Option<bool>) -> bool {
    ok.unwrap_or(false)
}

pub fn fail_open_is_fresh(ok: Option<bool>) -> bool {
    ok.unwrap_or(true)
}

pub fn discovered_callback_sink(
    from: Address,
    to: Option<Address>,
    value: U256,
    sinks: &[Address],
    banks: &[Address],
) -> Option<Address> {
    if !should_notice_callback_sink(from, to, value, sinks, banks) {
        return None;
    }
    to
}

pub fn should_upsert_discovered_sink(
    from: Address,
    to: Option<Address>,
    value: U256,
    known_rows: &[Address],
    banks: &[Address],
    dest_is_contract: Option<bool>,
    dest_looks_like_leftover: Option<bool>,
) -> Option<Address> {
    if dest_is_contract != Some(true) || dest_looks_like_leftover != Some(true) {
        return None;
    }
    discovered_callback_sink(from, to, value, known_rows, banks)
}

#[derive(Debug, Clone, PartialEq)]
pub struct CallbackHop {
    pub from: Address,
    pub to: Address,
    pub value: U256,
}

pub fn parse_call_tracer(result: &serde_json::Value) -> Vec<CallbackHop> {
    let mut hops = Vec::new();
    walk_call_tracer(result, &mut hops);
    hops
}

fn walk_call_tracer(node: &serde_json::Value, hops: &mut Vec<CallbackHop>) {
    if let Some(hop) = parse_call_hop(node) {
        hops.push(hop);
    }
    if let Some(calls) = node.get("calls").and_then(|v| v.as_array()) {
        for child in calls {
            walk_call_tracer(child, hops);
        }
    }
    for key in ["beforeEVMTransfers", "afterEVMTransfers"] {
        if let Some(rows) = node.get(key).and_then(|v| v.as_array()) {
            for row in rows {
                if let Some(hop) = parse_call_hop(row) {
                    hops.push(hop);
                }
            }
        }
    }
}

fn parse_call_hop(node: &serde_json::Value) -> Option<CallbackHop> {
    let from = node.get("from").and_then(|v| v.as_str())?.parse().ok()?;
    let to = node.get("to").and_then(|v| v.as_str())?.parse().ok()?;
    let value = parse_hex_u256(node.get("value").and_then(|v| v.as_str())?)?;
    if value.is_zero() {
        return None;
    }
    Some(CallbackHop { from, to, value })
}

pub fn callback_resolve_sleep(elapsed: Duration) -> Option<Duration> {
    if elapsed >= CALLBACK_RESOLVE_BUDGET {
        None
    } else if elapsed < Duration::from_millis(1_800) {
        Some(Duration::from_millis(300))
    } else {
        Some(Duration::from_secs(2))
    }
}

pub const FEED_UNHEALTHY_GRACE: Duration = Duration::from_secs(5);

pub fn rpc_fallback_should_crawl(
    feed_healthy: bool,
    unhealthy_for: Duration,
    ever_healthy: bool,
) -> bool {
    ever_healthy && !feed_healthy && unhealthy_for >= FEED_UNHEALTHY_GRACE
}

pub fn rpc_fallback_resume_cursor(latest: u64, backfill: u64) -> u64 {
    latest.saturating_sub(backfill)
}

pub fn is_rpc_capacity_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("429") || lower.contains("capacity limit")
}

pub fn callback_trace_should_retry(attempt: u32, elapsed: Duration, error: &str) -> bool {
    if is_rpc_capacity_error(error) {
        return false;
    }
    let lower = error.to_ascii_lowercase();
    if lower.contains("method not found") || lower.contains("does not exist") {
        return false;
    }
    attempt < CALLBACK_TRACE_ATTEMPTS && elapsed < CALLBACK_TRACE_BUDGET
}

pub fn decode_leftover_batch(leftover: Address, input: &[u8]) -> Option<Vec<CallbackHop>> {
    if input.len() < 4 {
        return None;
    }
    let selector: [u8; 4] = input[0..4].try_into().ok()?;
    if !LEFTOVER_BATCH_SELECTORS.contains(&selector) {
        return None;
    }
    let data = &input[4..];
    if data.len() < 64 {
        return None;
    }
    let dests_off = word_usize(data, 0)?;
    let vals_off = word_usize(data, 32)?;
    let dests = read_address_array(data, dests_off)?;
    let vals = read_u256_array(data, vals_off)?;
    if dests.len() != vals.len() || dests.is_empty() || dests.len() > 32 {
        return None;
    }
    Some(
        dests
            .into_iter()
            .zip(vals)
            .filter(|(_, value)| !value.is_zero())
            .map(|(to, value)| CallbackHop {
                from: leftover,
                to,
                value,
            })
            .collect(),
    )
}

fn word_usize(data: &[u8], offset: usize) -> Option<usize> {
    let word = data.get(offset..offset.checked_add(32)?)?;
    let value = U256::from_be_slice(word);
    usize::try_from(value).ok()
}

fn read_address_array(data: &[u8], offset: usize) -> Option<Vec<Address>> {
    let n = word_usize(data, offset)?;
    if n > 32 {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    let mut cursor = offset.checked_add(32)?;
    for _ in 0..n {
        let word = data.get(cursor..cursor.checked_add(32)?)?;
        out.push(Address::from_slice(&word[12..32]));
        cursor = cursor.checked_add(32)?;
    }
    Some(out)
}

fn read_u256_array(data: &[u8], offset: usize) -> Option<Vec<U256>> {
    let n = word_usize(data, offset)?;
    if n > 32 {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    let mut cursor = offset.checked_add(32)?;
    for _ in 0..n {
        let word = data.get(cursor..cursor.checked_add(32)?)?;
        out.push(U256::from_be_slice(word));
        cursor = cursor.checked_add(32)?;
    }
    Some(out)
}

fn parse_hex_u256(raw: &str) -> Option<U256> {
    raw.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::desk::c0e40_desk;
    use crate::detect::CALLBACK_COPY_MIN_WEI;

    fn fresh_eoa() -> Address {
        addr("0x1f944eeb6ec3ec869959f389cecb69301e20f7ed")
    }

    fn sinks() -> Vec<Address> {
        callback_sinks().to_vec()
    }

    #[test]
    fn nine_eth_from_sink_to_fresh_eoa_arms() {
        let d = classify_callback(
            sink_323ebaf1(),
            fresh_eoa(),
            U256::from(9_000_000_000_000_000_000u128),
            &sinks(),
            &[],
            DestStatus::Unknown,
            false,
            true,
        );
        assert_eq!(
            d,
            CallbackDecision::Arm {
                to: fresh_eoa(),
                eth: 9.0
            }
        );
    }

    #[test]
    fn twenty_one_eth_to_c0e40_is_drain_not_arm() {
        let d = classify_callback(
            sink_323ebaf1(),
            c0e40_desk(),
            U256::from(21_430_000_000_000_000_000u128),
            &sinks(),
            &[],
            DestStatus::Unknown,
            false,
            true,
        );
        assert!(matches!(d, CallbackDecision::Skip("drain to bank")));
        assert!(never_arm().contains(&c0e40_desk()));
        assert!(callback_desk_banks().contains(&c0e40_desk()));
    }

    #[test]
    fn nine_eth_to_contract_skips() {
        let d = classify_callback(
            sink_323ebaf1(),
            fresh_eoa(),
            U256::from(9_000_000_000_000_000_000u128),
            &sinks(),
            &[],
            DestStatus::Unknown,
            true,
            true,
        );
        assert!(matches!(d, CallbackDecision::Skip("not eoa")));
    }

    #[test]
    fn nine_eth_to_already_leader_skips() {
        let d = classify_callback(
            sink_323ebaf1(),
            fresh_eoa(),
            U256::from(9_000_000_000_000_000_000u128),
            &sinks(),
            &[],
            DestStatus::EnabledLeader,
            false,
            true,
        );
        assert!(matches!(d, CallbackDecision::Skip("already leader")));
    }

    #[test]
    fn nine_eth_to_treasury_skips() {
        let treasury = crate::detect::spinner();
        let d = classify_callback(
            sink_323ebaf1(),
            treasury,
            U256::from(9_000_000_000_000_000_000u128),
            &sinks(),
            &[treasury],
            DestStatus::Unknown,
            false,
            true,
        );
        assert!(matches!(d, CallbackDecision::Skip("never-arm destination")));
    }

    #[test]
    fn six_eth_from_sink_to_fresh_eoa_arms() {
        let d = classify_callback(
            sink_323ebaf1(),
            fresh_eoa(),
            U256::from(6_000_000_000_000_000_000u128),
            &sinks(),
            &[],
            DestStatus::Unknown,
            false,
            true,
        );
        assert_eq!(
            d,
            CallbackDecision::Arm {
                to: fresh_eoa(),
                eth: 6.0
            }
        );
    }

    #[test]
    fn three_eth_from_sink_to_fresh_eoa_arms() {
        for (wei, eth) in [
            (3_000_000_000_000_000_000u128, 3.0),
            (3_300_000_000_000_000_000u128, 3.3),
            (6_000_000_000_000_000_000u128, 6.0),
            (9_000_000_000_000_000_000u128, 9.0),
        ] {
            let d = classify_callback(
                sink_323ebaf1(),
                fresh_eoa(),
                U256::from(wei),
                &sinks(),
                &[],
                DestStatus::Unknown,
                false,
                true,
            );
            assert_eq!(
                d,
                CallbackDecision::Arm {
                    to: fresh_eoa(),
                    eth
                },
                "{wei}"
            );
        }
    }

    #[test]
    fn two_ninety_nine_and_twelve_skip() {
        for wei in [
            2_990_000_000_000_000_000u128,
            2_000_000_000_000_000_000u128,
            12_000_000_000_000_000_000u128,
        ] {
            let d = classify_callback(
                sink_323ebaf1(),
                fresh_eoa(),
                U256::from(wei),
                &sinks(),
                &[],
                DestStatus::Unknown,
                false,
                true,
            );
            assert!(
                matches!(d, CallbackDecision::Skip("outside 3-12 ETH")),
                "{wei}"
            );
        }
    }

    #[test]
    fn dust_and_band_edges_skip() {
        for wei in [
            20_000_000_000_000_000u128,
            2_990_000_000_000_000_000u128,
            12_000_000_000_000_000_000u128,
        ] {
            let d = classify_callback(
                sink_323ebaf1(),
                fresh_eoa(),
                U256::from(wei),
                &sinks(),
                &[],
                DestStatus::Unknown,
                false,
                true,
            );
            assert!(
                matches!(d, CallbackDecision::Skip("outside 3-12 ETH")),
                "{wei}"
            );
        }
    }

    #[test]
    fn nine_eth_from_non_sink_skips() {
        let d = classify_callback(
            fresh_eoa(),
            addr("0x258c7a333a4c780c98c52073a890ca07a314874d"),
            U256::from(9_000_000_000_000_000_000u128),
            &sinks(),
            &[],
            DestStatus::Unknown,
            false,
            true,
        );
        assert!(matches!(d, CallbackDecision::Skip("not sink")));
    }

    #[test]
    fn not_fresh_skips() {
        let d = classify_callback(
            sink_323ebaf1(),
            fresh_eoa(),
            U256::from(9_000_000_000_000_000_000u128),
            &sinks(),
            &[],
            DestStatus::Unknown,
            false,
            false,
        );
        assert!(matches!(d, CallbackDecision::Skip("not fresh")));
    }

    #[test]
    fn drain_native_from_callback_leader_to_sink() {
        assert!(classify_callback_drain(
            true,
            Some(sink_323ebaf1()),
            U256::from(21_000_000_000_000_000_000u128),
            &sinks(),
        ));
        assert!(!classify_callback_drain(
            false,
            Some(sink_323ebaf1()),
            U256::from(21_000_000_000_000_000_000u128),
            &sinks(),
        ));
        assert!(!classify_callback_drain(
            true,
            Some(sink_323ebaf1()),
            U256::from(9_000_000_000_000_000_000u128),
            &sinks(),
        ));
    }

    #[test]
    fn bank_two_eth_notices_unknown_and_does_not_fetch() {
        let unknown = addr("0x14a3f4c7c2168f9c5dafe6079004b860a9fd18ba");
        assert!(should_notice_callback_sink(
            c0e40_desk(),
            Some(unknown),
            U256::from(2_000_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert!(!should_fetch_callback_internals(
            c0e40_desk(),
            Some(unknown),
            U256::from(2_000_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert_eq!(
            discovered_callback_sink(
                c0e40_desk(),
                Some(unknown),
                U256::from(2_000_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
            ),
            Some(unknown)
        );
        assert!(should_keep_callback_tx(
            c0e40_desk(),
            Some(unknown),
            U256::from(2_000_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert!(!should_keep_callback_tx(
            c0e40_desk(),
            Some(unknown),
            U256::from(300_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert!(!should_notice_callback_sink(
            c0e40_desk(),
            Some(unknown),
            U256::from(1_990_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
    }

    #[test]
    fn fetch_three_eth_to_leftover_or_from_bank() {
        assert!(should_fetch_callback_internals(
            fresh_eoa(),
            Some(sink_323ebaf1()),
            U256::from(3_000_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert!(!should_fetch_callback_internals(
            fresh_eoa(),
            Some(sink_323ebaf1()),
            U256::from(2_990_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
    }

    #[test]
    fn fetch_internals_only_for_fat_native_into_sink() {
        let other = fresh_eoa();
        assert!(should_fetch_callback_internals(
            other,
            Some(sink_323ebaf1()),
            U256::from(9_240_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert!(!should_fetch_callback_internals(
            other,
            Some(sink_323ebaf1()),
            U256::from(20_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert!(!should_fetch_callback_internals(
            other,
            Some(fresh_eoa()),
            U256::from(9_240_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
    }

    #[test]
    fn six_ad_three_eth_to_sink_fetches() {
        let six_ad = addr("0x6ad398c103c6faae46a33c936acb72895b802d1e");
        assert!(should_fetch_callback_internals(
            six_ad,
            Some(sink_323ebaf1()),
            U256::from(3_490_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert!(!never_arm().contains(&fresh_eoa()));
        assert!(never_arm().contains(&six_ad));
    }

    #[test]
    fn desk_bank_six_twenty_four_to_sink_or_unknown_fetches() {
        let unknown = addr("0x14a3f4c7c2168f9c5dafe6079004b860a9fd18ba");
        assert!(should_fetch_callback_internals(
            c0e40_desk(),
            Some(sink_323ebaf1()),
            U256::from(6_240_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert!(should_fetch_callback_internals(
            c0e40_desk(),
            Some(unknown),
            U256::from(6_240_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert!(should_fetch_callback_internals(
            fresh_eoa(),
            Some(sink_323ebaf1()),
            U256::from(6_240_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
    }

    #[test]
    fn desk_bank_six_twenty_four_to_unknown_contract_discovers() {
        let unknown = addr("0x14a3f4c7c2168f9c5dafe6079004b860a9fd18ba");
        assert_eq!(
            discovered_callback_sink(
                c0e40_desk(),
                Some(unknown),
                U256::from(6_240_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
            ),
            Some(unknown)
        );
        assert_eq!(
            should_upsert_discovered_sink(
                c0e40_desk(),
                Some(unknown),
                U256::from(6_240_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
                Some(true),
                Some(true),
            ),
            Some(unknown)
        );
    }

    #[test]
    fn desk_bank_nine_to_unknown_contract_fetches_and_discovers() {
        let unknown = addr("0x14a3f4c7c2168f9c5dafe6079004b860a9fd18ba");
        let printer = addr("0x47be5805fa017961914305c64aedfff9b6fa1783");
        assert!(should_fetch_callback_internals(
            c0e40_desk(),
            Some(unknown),
            U256::from(9_240_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert_eq!(
            discovered_callback_sink(
                c0e40_desk(),
                Some(unknown),
                U256::from(9_240_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
            ),
            Some(unknown)
        );
        let mut effective = sinks();
        effective.push(unknown);
        assert!(matches!(
            classify_callback(
                unknown,
                printer,
                U256::from(9_000_000_000_000_000_000u128),
                &effective,
                &[],
                DestStatus::Unknown,
                false,
                true,
            ),
            CallbackDecision::Arm { to, eth } if to == printer && (eth - 9.0).abs() < 1e-9
        ));
        assert!(!should_fetch_callback_internals(
            c0e40_desk(),
            Some(unknown),
            U256::from(300_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert_eq!(
            discovered_callback_sink(
                fresh_eoa(),
                Some(unknown),
                U256::from(9_240_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
            ),
            None
        );
    }

    #[test]
    fn desk_bank_nine_to_known_sink_does_not_discover() {
        assert_eq!(
            discovered_callback_sink(
                c0e40_desk(),
                Some(sink_323ebaf1()),
                U256::from(9_240_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
            ),
            None
        );
        assert!(should_fetch_callback_internals(
            c0e40_desk(),
            Some(sink_323ebaf1()),
            U256::from(9_240_000_000_000_000_000u128),
            &sinks(),
            &callback_desk_banks(),
        ));
        assert_eq!(
            should_upsert_discovered_sink(
                c0e40_desk(),
                Some(sink_323ebaf1()),
                U256::from(9_240_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
                Some(true),
                Some(true),
            ),
            None
        );
    }

    #[test]
    fn disabled_known_row_is_not_rediscovered_or_upserted() {
        let disabled = addr("0x14a3f4c7c2168f9c5dafe6079004b860a9fd18ba");
        let mut known = sinks();
        known.push(disabled);
        assert_eq!(
            discovered_callback_sink(
                c0e40_desk(),
                Some(disabled),
                U256::from(9_240_000_000_000_000_000u128),
                &known,
                &callback_desk_banks(),
            ),
            None
        );
        assert_eq!(
            should_upsert_discovered_sink(
                c0e40_desk(),
                Some(disabled),
                U256::from(9_240_000_000_000_000_000u128),
                &known,
                &callback_desk_banks(),
                Some(true),
                Some(true),
            ),
            None
        );
        assert_eq!(
            discovered_callback_sink(
                c0e40_desk(),
                Some(disabled),
                U256::from(9_240_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
            ),
            Some(disabled)
        );
    }

    fn leftover_trio_bytecode() -> Vec<u8> {
        let mut code = vec![0x60, 0x80, 0x60, 0x40];
        code.extend_from_slice(&[0x72, 0xc5, 0xf7, 0xcd]);
        code.extend_from_slice(&[0x0e, 0xdf, 0x21, 0x20]);
        code.extend_from_slice(&[0x80, 0xb3, 0xe1, 0xf2]);
        code
    }

    #[test]
    fn leftover_fingerprint_trio_and_hash() {
        let trio = leftover_trio_bytecode();
        assert!(looks_like_leftover_code(&trio));
        let mut missing = leftover_trio_bytecode();
        missing.truncate(8);
        assert!(!looks_like_leftover_code(&missing));
        assert!(!looks_like_leftover_code(&[]));
        let hashed = b"instant-leftover-clone";
        if leftover_runtime_codehash(hashed) == LEFTOVER_CODEHASH {
            assert!(looks_like_leftover_code(hashed));
        }
    }

    #[test]
    fn upsert_requires_leftover_fingerprint() {
        let unknown = addr("0x14a3f4c7c2168f9c5dafe6079004b860a9fd18ba");
        assert_eq!(
            should_upsert_discovered_sink(
                c0e40_desk(),
                Some(unknown),
                U256::from(2_000_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
                Some(true),
                Some(true),
            ),
            Some(unknown)
        );
        assert_eq!(
            should_upsert_discovered_sink(
                c0e40_desk(),
                Some(unknown),
                U256::from(2_000_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
                Some(true),
                Some(false),
            ),
            None
        );
        assert_eq!(
            should_upsert_discovered_sink(
                c0e40_desk(),
                Some(unknown),
                U256::from(2_000_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
                Some(true),
                None,
            ),
            None
        );
    }

    #[test]
    fn upsert_requires_confirmed_contract() {
        let unknown = addr("0x14a3f4c7c2168f9c5dafe6079004b860a9fd18ba");
        assert_eq!(
            should_upsert_discovered_sink(
                c0e40_desk(),
                Some(unknown),
                U256::from(9_240_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
                Some(true),
                Some(true),
            ),
            Some(unknown)
        );
        assert_eq!(
            should_upsert_discovered_sink(
                c0e40_desk(),
                Some(unknown),
                U256::from(9_240_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
                Some(false),
                Some(true),
            ),
            None
        );
        assert_eq!(
            should_upsert_discovered_sink(
                c0e40_desk(),
                Some(unknown),
                U256::from(9_240_000_000_000_000_000u128),
                &sinks(),
                &callback_desk_banks(),
                None,
                Some(true),
            ),
            None
        );
    }

    #[test]
    fn seeded_sinks_are_never_arm() {
        for sink in callback_sinks() {
            assert!(never_arm().contains(&sink), "{sink}");
        }
    }

    #[test]
    fn call_tracer_keeps_sink_nine_and_dust() {
        let sink = addr("0x17258d70086afccc54a6c319b6448eed9dd2f633");
        let printer = addr("0xfa2a664a1254d59a96d24a47fa0d5d537f727ec0");
        let dust = addr("0xb351720424712758ca5a83bf90205518c5775c31");
        let tree = serde_json::json!({
            "from": "0xc0e40feb41bfd9dd71acb098da0c7755a3ea792a",
            "to": "0x17258d70086afccc54a6c319b6448eed9dd2f633",
            "value": "0x8043df737be0000",
            "type": "CALL",
            "calls": [
                {
                    "from": "0x17258d70086afccc54a6c319b6448eed9dd2f633",
                    "to": "0xfa2a664a1254d59a96d24a47fa0d5d537f727ec0",
                    "value": "0x7ce66c50e2840000",
                    "type": "CALL"
                },
                {
                    "from": "0x17258d70086afccc54a6c319b6448eed9dd2f633",
                    "to": "0xb351720424712758ca5a83bf90205518c5775c31",
                    "value": "0xd529ae9e860000",
                    "type": "CALL"
                }
            ]
        });
        let hops = parse_call_tracer(&tree);
        assert_eq!(hops.len(), 3);
        assert_eq!(hops[1].from, sink);
        assert_eq!(hops[1].to, printer);
        assert_eq!(hops[1].value, U256::from(9_000_000_000_000_000_000u128));
        assert_eq!(hops[2].to, dust);
        assert_eq!(hops[2].value, U256::from(60_000_000_000_000_000u128));
        assert!(matches!(
            classify_callback(
                hops[1].from,
                hops[1].to,
                hops[1].value,
                &sinks(),
                &[],
                DestStatus::Unknown,
                false,
                true,
            ),
            CallbackDecision::Arm { to, eth } if to == printer && (eth - 9.0).abs() < 1e-9
        ));
        assert!(matches!(
            classify_callback(
                hops[2].from,
                hops[2].to,
                hops[2].value,
                &sinks(),
                &[],
                DestStatus::Unknown,
                false,
                true,
            ),
            CallbackDecision::Skip("outside 3-12 ETH")
        ));
    }

    #[test]
    fn arm_candidate_skips_rpc_for_cheap_rejects() {
        assert!(callback_arm_candidate(
            sink_323ebaf1(),
            fresh_eoa(),
            U256::from(3_300_000_000_000_000_000u128),
            &sinks(),
            &[],
            DestStatus::Unknown,
        ));
        assert!(!callback_arm_candidate(
            sink_323ebaf1(),
            fresh_eoa(),
            U256::from(2_990_000_000_000_000_000u128),
            &sinks(),
            &[],
            DestStatus::Unknown,
        ));
        assert!(!callback_arm_candidate(
            fresh_eoa(),
            fresh_eoa(),
            U256::from(6_000_000_000_000_000_000u128),
            &sinks(),
            &[],
            DestStatus::Unknown,
        ));
    }

    #[test]
    fn dest_checks_fail_open() {
        assert!(!fail_open_is_contract(None));
        assert!(!fail_open_is_contract(Some(false)));
        assert!(fail_open_is_contract(Some(true)));
        assert!(fail_open_is_fresh(None));
        assert!(fail_open_is_fresh(Some(true)));
        assert!(!fail_open_is_fresh(Some(false)));
    }

    #[test]
    fn resolve_sleep_is_fast_then_slow_then_done() {
        assert_eq!(
            callback_resolve_sleep(Duration::from_millis(0)),
            Some(Duration::from_millis(300))
        );
        assert_eq!(
            callback_resolve_sleep(Duration::from_millis(1_799)),
            Some(Duration::from_millis(300))
        );
        assert_eq!(
            callback_resolve_sleep(Duration::from_millis(1_800)),
            Some(Duration::from_secs(2))
        );
        assert_eq!(callback_resolve_sleep(Duration::from_secs(45)), None);
    }

    #[test]
    fn leftover_floors_stay_at_notice_two_fetch_three() {
        assert_eq!(CALLBACK_NOTICE_WEI, 2_000_000_000_000_000_000);
        assert_eq!(CALLBACK_FETCH_WEI, 3_000_000_000_000_000_000);
        assert_eq!(CALLBACK_MIN_WEI, 3_000_000_000_000_000_000);
    }

    #[test]
    fn fallback_does_not_crawl_until_a_healthy_feed_drops() {
        assert!(!rpc_fallback_should_crawl(false, Duration::from_secs(60), false));
        assert!(!rpc_fallback_should_crawl(true, Duration::ZERO, true));
        assert!(!rpc_fallback_should_crawl(
            false,
            Duration::from_secs(4),
            true
        ));
        assert!(rpc_fallback_should_crawl(
            false,
            Duration::from_secs(5),
            true
        ));
    }

    #[test]
    fn fallback_resume_cursor_only_backfills_two_blocks() {
        assert_eq!(rpc_fallback_resume_cursor(100, 2), 98);
        assert_eq!(rpc_fallback_resume_cursor(1, 2), 0);
    }

    #[test]
    fn capacity_errors_abort_resolve() {
        assert!(is_rpc_capacity_error(
            "HTTP error 429 with body: Monthly capacity limit exceeded"
        ));
        assert!(is_rpc_capacity_error("code\":429"));
        assert!(!is_rpc_capacity_error("callback trace not ready"));
        assert!(!is_rpc_capacity_error("execution reverted"));
    }

    fn word_addr(addr: &str) -> String {
        format!("{:0>64}", addr.trim_start_matches("0x"))
    }

    fn word_u256(wei: u128) -> String {
        format!("{wei:064x}")
    }

    #[test]
    fn decode_leftover_batch_one_printer() {
        let leftover: Address = "0x17258d70086afccc54a6c319b6448eed9dd2f633".parse().unwrap();
        let printer: Address = "0x8b8f497307cd8e6714426f5b11924b40f5cc927a".parse().unwrap();
        // selector + dests@0x40 + vals@0x80 + len1 + dest + len1 + 6e18
        let hex = format!(
            "72c5f7cd{:064x}{:064x}{:064x}{}{:064x}{}",
            0x40u64,
            0x80u64,
            1u64,
            word_addr("0x8b8f497307cd8e6714426f5b11924b40f5cc927a"),
            1u64,
            word_u256(6_000_000_000_000_000_000),
        );
        let input = hex::decode(hex).unwrap();
        let hops = decode_leftover_batch(leftover, &input).expect("decode");
        assert_eq!(hops.len(), 1);
        assert_eq!(hops[0].from, leftover);
        assert_eq!(hops[0].to, printer);
        assert_eq!(hops[0].value, U256::from(6_000_000_000_000_000_000u128));
    }

    #[test]
    fn decode_leftover_batch_skips_dust_keeps_printer() {
        let leftover: Address = "0x0048236efc26147a1f1f61512495f9ad6a9161db".parse().unwrap();
        let printer: Address = "0x1f944eeb6ec3ec869959f389cecb69301e20f7ed".parse().unwrap();
        let dust: Address = "0xc417a07d795fa87b0e03c5af33362c751071fac9".parse().unwrap();
        let hex = format!(
            "0edf2120{:064x}{:064x}{:064x}{}{}{:064x}{}{}",
            0x40u64,
            0x40 + 32 + 32 * 2,
            2u64,
            word_addr("0x1f944eeb6ec3ec869959f389cecb69301e20f7ed"),
            word_addr("0xc417a07d795fa87b0e03c5af33362c751071fac9"),
            2u64,
            word_u256(9_000_000_000_000_000_000),
            word_u256(60_000_000_000_000_000),
        );
        let input = hex::decode(hex).unwrap();
        let hops = decode_leftover_batch(leftover, &input).expect("decode");
        assert_eq!(hops.len(), 2);
        assert_eq!(hops[0].to, printer);
        assert_eq!(hops[0].value, U256::from(9_000_000_000_000_000_000u128));
        assert_eq!(hops[1].to, dust);
    }

    #[test]
    fn decode_leftover_batch_unknown_selector_is_none() {
        let leftover = Address::ZERO;
        let mut input = vec![0x80, 0xb3, 0xe1, 0xf2];
        input.extend(std::iter::repeat(0u8).take(128));
        assert!(decode_leftover_batch(leftover, &input).is_none());
    }

    #[test]
    fn leftover_floors_unchanged() {
        assert_eq!(CALLBACK_NOTICE_WEI, 2_000_000_000_000_000_000);
        assert_eq!(CALLBACK_FETCH_WEI, 3_000_000_000_000_000_000);
        assert_eq!(CALLBACK_MIN_WEI, 3_000_000_000_000_000_000);
        assert_eq!(CALLBACK_COPY_MIN_WEI, 1_900_000_000_000_000_000);
    }

    #[test]
    fn callback_trace_retries_cap() {
        assert!(callback_trace_should_retry(1, Duration::from_millis(100), "not indexed"));
        assert!(!callback_trace_should_retry(3, Duration::from_millis(100), "not indexed"));
        assert!(!callback_trace_should_retry(1, Duration::from_secs(8), "not indexed"));
        assert!(!callback_trace_should_retry(1, Duration::from_millis(10), "429"));
        assert!(!callback_trace_should_retry(1, Duration::from_millis(10), "method not found"));
    }
}
