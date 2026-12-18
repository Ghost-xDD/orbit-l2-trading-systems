//! Census per rostered tape (spec §6.3). Every swap-class tx is Exact or
//! `Skip(KnownUnadapted)` with a reason; ignore/pending-class never Exact; a new
//! selector fails loudly. Pinned counts per leader live in the tests below and
//! are derived from the committed tapes — when a tape is refreshed, re-derive
//! them and explain every delta in the commit message.

use crate::index::WarmIndex;
use crate::recover::RecoveredTx;
use crate::replay::{detect_once, load_replay_text};
use crate::roster::{LeaderCfg, Roster};
use crate::state::DeskState;
use alloy::primitives::{address, Address, B256, U256};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

/// Empty-calldata selector. Also absorbs 1–3-byte calldata and a genuine `0x00000000`
/// selector, because `FeedTx::selector` zero-fills anything shorter than 4 bytes.
pub const EMPTY: [u8; 4] = [0; 4];

pub struct Table {
    pub tag: &'static str,
    pub leader: Address,
    pub tape: &'static str,
    pub swap: &'static [[u8; 4]],
    pub pending: &'static [[u8; 4]],
    pub ignore: &'static [[u8; 4]],
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub rows: usize,
    pub swap_txs: usize,
    pub exact: usize,
    pub reasons: BTreeMap<&'static str, usize>,
    pub pending_txs: usize,
    pub ignore_txs: usize,
    pub by_selector: BTreeMap<String, (usize, usize)>,
}

pub fn has_tape(tape: &str) -> bool {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join(tape)
        .is_file()
}

pub fn rows_of(tape: &str) -> (String, Vec<RecoveredTx>) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join(tape);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let txs = load_replay_text(&text).expect("jsonl");
    (text, txs)
}

fn sel_hex(s: [u8; 4]) -> String {
    format!("0x{}", alloy::primitives::hex::encode(s))
}

pub fn census(t: &Table) -> Outcome {
    let (_, txs) = rows_of(t.tape);
    assert!(txs.len() > 20, "{} tape too thin — rerun the pull", t.tag);
    assert!(
        txs.iter().all(|x| x.from == t.leader),
        "{} tape has foreign senders",
        t.tag
    );
    let mut roster = Roster::default();
    roster.upsert(t.leader, LeaderCfg::with_min_leader_wei(U256::ZERO));
    let mut state = DeskState::default();
    let mut idx = WarmIndex::default();
    let rows = detect_once(&txs, false, &mut roster, &mut state, &mut idx);

    // Per-tx rule: the first row decides. Invariant this leans on: every venue's
    // `decode_all` today is either the `Venue` default (one row) or UR's (all rows
    // `Exact`, or a single `None`), so a tx's rows never disagree on `tier == "exact"`.
    // Checked below so a future mixed-row venue fails loudly instead of being judged
    // by row order.
    let mut first_exact: BTreeMap<B256, bool> = BTreeMap::new();
    for row in &rows {
        let exact = row.tier == "exact";
        match first_exact.get(&row.tx_hash) {
            None => {
                first_exact.insert(row.tx_hash, exact);
            }
            Some(first) => assert_eq!(
                *first, exact,
                "{} {:#x}: rows of one tx disagree on tier == \"exact\" (first={first} this={})",
                t.tag, row.tx_hash, row.tier
            ),
        }
    }

    let mut out = Outcome {
        rows: rows.len(),
        ..Default::default()
    };
    // selector → (count, first tx hash)
    let mut unknown: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut seen = HashSet::new();
    for row in &rows {
        if !seen.insert(row.tx_hash) {
            continue; // multi-trade tx: the first row decides (rows agree, see above)
        }
        let sel = row.selector.expect("detect stamps selector on every row");
        let h = format!("{:#x}", row.tx_hash);
        let exact = row.tier == "exact";
        if t.swap.contains(&sel) {
            out.swap_txs += 1;
            let e = out.by_selector.entry(sel_hex(sel)).or_insert((0, 0));
            if exact {
                out.exact += 1;
                e.0 += 1;
            } else if row.decision == "Skip(KnownUnadapted)" {
                let r = row.unadapted_reason.unwrap_or_else(|| {
                    panic!(
                        "{} {h} {}: KnownUnadapted without a reason",
                        t.tag,
                        sel_hex(sel)
                    )
                });
                *out.reasons.entry(r.label()).or_insert(0) += 1;
                e.1 += 1;
            } else {
                panic!(
                    "{} {h} {}: swap-class tx neither exact nor reasoned (tier={} decision={})",
                    t.tag,
                    sel_hex(sel),
                    row.tier,
                    row.decision
                );
            }
        } else if t.pending.contains(&sel) {
            out.pending_txs += 1;
            assert!(
                !exact,
                "{} {h} {}: pending-class must not be exact",
                t.tag,
                sel_hex(sel)
            );
        } else if t.ignore.contains(&sel) {
            out.ignore_txs += 1;
            assert!(
                !exact,
                "{} {h} {}: ignore-class must not be exact",
                t.tag,
                sel_hex(sel)
            );
        } else {
            unknown
                .entry(sel_hex(sel))
                .or_insert_with(|| (0, h.clone()))
                .0 += 1;
        }
    }
    assert!(
        unknown.is_empty(),
        "new {} selectors {unknown:?} (selector: (count, first tx)) — add an arm or classify with trace evidence; never widen ignore silently",
        t.tag
    );
    eprintln!(
        "{} census: rows={} swap_txs={} exact={} reasons={:?} pending={} by_selector={:?}",
        t.tag, out.rows, out.swap_txs, out.exact, out.reasons, out.pending_txs, out.by_selector
    );
    out
}

pub const IGNORE_COMMON: [[u8; 4]; 12] = [
    EMPTY,
    [0x49, 0x29, 0x0c, 0x1c], // Relay
    [0x2e, 0x1a, 0x7d, 0x4d], // WETH withdraw
    [0xa9, 0x05, 0x9c, 0xbb], // transfer
    [0x09, 0x5e, 0xa7, 0xb3], // approve
    [0x87, 0x20, 0x1b, 0x41], // Seaport
    [0x17, 0x94, 0x95, 0x8f], // LiFi
    [0xa3, 0x44, 0x3f, 0xaa],
    [0x09, 0x2e, 0x8f, 0xa4],
    [0x01, 0x93, 0xb9, 0xfc],
    [0x3f, 0xb1, 0x75, 0x19],
    [0xd5, 0x05, 0xac, 0xcf], // permit
];

/// Evidence: debug_traceTransaction callTracer, 2026-09-08. Each entry names one
/// sample. Re-trace before touching this list.
pub const IGNORE_2FD1: [[u8; 4]; 18] = [
    IGNORE_COMMON[0],
    IGNORE_COMMON[1],
    IGNORE_COMMON[2],
    IGNORE_COMMON[3],
    IGNORE_COMMON[4],
    IGNORE_COMMON[5],
    IGNORE_COMMON[6],
    IGNORE_COMMON[7],
    IGNORE_COMMON[8],
    IGNORE_COMMON[9],
    IGNORE_COMMON[10],
    IGNORE_COMMON[11],
    // 0xcd6e13f7 multicall → 0xb92fe925: ETH→USDG then depositErc20 into bridge 0x4cd00e38.
    // tx 0xc247173ac5e33aabde8f1827ae6627baf0489080af7f1c99df17a81966161896
    [0xcd, 0x6e, 0x13, 0xf7],
    // 0xa0712d68 mint(uint256) → NFT mint (25 Transfers + onMint hooks).
    // tx 0x8adcf55c5d1c1c3a98b926a3e1190927cf33f243df68b3a332a4c87c402e8c58
    [0xa0, 0x71, 0x2d, 0x68],
    // 0x2213bc0b exec → bridge(bytes32,…) / USDG→ETH; funding only.
    // tx 0xba233ac9f1742cdc9cb2544a793dfed0d7d40c72c2102a1da49518985aa745ef
    [0x22, 0x13, 0xbc, 0x0b],
    // 0xaae298cf → 0x4693fa70 / 0x57749668: transferFrom + quote + order event; no swap log.
    // tx 0x41d53b258b97956822cad1ec82e77e13d4d7d8c2c164250dd7464ac0be629041
    [0xaa, 0xe2, 0x98, 0xcf],
    // 0x46ec278a swapWithBackendSignature: stable 0xd5f38791 → ETH, backend-signed.
    // tx 0x3b111a6c6f9120702f2bba6b7bde48bb750129d30141ff381539469ef4b33830
    [0x46, 0xec, 0x27, 0x8a],
    // 0xf10a8664 → vault: mint shares 0xf686b9d0 + deposit 0xd22e88ba.
    // tx 0x983e516e90f7c257f412512e5308fbdc87e660e99e53c536f8424628040f9d7b
    [0xf1, 0x0a, 0x86, 0x64],
    // (0xde159148 / 0xf99df3d4 / 0xd6febde8 are NOT here: they are meme trades on
    //  foreign venues and are claimed by misc_swap with reason foreign_venue.)
];

pub const IGNORE_BATCH_3F43: [[u8; 4]; 14] = [
    IGNORE_COMMON[0],
    IGNORE_COMMON[1],
    IGNORE_COMMON[2],
    IGNORE_COMMON[3],
    IGNORE_COMMON[4],
    IGNORE_COMMON[5],
    IGNORE_COMMON[6],
    IGNORE_COMMON[7],
    IGNORE_COMMON[8],
    IGNORE_COMMON[9],
    IGNORE_COMMON[10],
    IGNORE_COMMON[11],
    // 0x66f658e9 batchTransferNative(address[],uint256[]) → 0x3f43479c: ETH fan-out.
    // tx 0x3dea60856b320cdbb24b05e56f93ef10eb4e3e7ff205348b188b759e853bec2f
    [0x66, 0xf6, 0x58, 0xe9],
    // 0x20651d5d batchTransferToken(address,address[],uint256[]) → 0x3f43479c: transferFrom fan-out.
    // tx 0x1b1580270b4bed17cc180242040817c58383e7e0aafffbf5228e85407b6fbed3
    [0x20, 0x65, 0x1d, 0x5d],
];

pub const IGNORE_547DD6: [[u8; 4]; 15] = [
    IGNORE_COMMON[0],
    IGNORE_COMMON[1],
    IGNORE_COMMON[2],
    IGNORE_COMMON[3],
    IGNORE_COMMON[4],
    IGNORE_COMMON[5],
    IGNORE_COMMON[6],
    IGNORE_COMMON[7],
    IGNORE_COMMON[8],
    IGNORE_COMMON[9],
    IGNORE_COMMON[10],
    IGNORE_COMMON[11],
    // 0x609ea081 depositNative(...) → 0x97ccdbea → Across-style deposit on 0xd29c85f1.
    // tx 0x6d9c733807d2bad5a0af1d9a6ea57a3d56d1bc8f40bc811fe7e5cc2a9d137f0d
    [0x60, 0x9e, 0xa0, 0x81],
    // 0x110560ad swapAndBridge(...) → 0x97ccdbea: performSwap then deposit.
    // tx 0x83670e1cd5a13ef66554708e8afaaca51cc4c7d4195ac290db60826f613f3651
    [0x11, 0x05, 0x60, 0xad],
    // 0xcd6e13f7 → 0xb92fe925 swap-to-bridge (same as 2fd1).
    // tx 0x2680ece7279653d5b222829ed269a61ed9c28b8d7922a272f9cc4726a7957412
    [0xcd, 0x6e, 0x13, 0xf7],
];

pub const IGNORE_3A13: [[u8; 4]; 13] = [
    IGNORE_COMMON[0],
    IGNORE_COMMON[1],
    IGNORE_COMMON[2],
    IGNORE_COMMON[3],
    IGNORE_COMMON[4],
    IGNORE_COMMON[5],
    IGNORE_COMMON[6],
    IGNORE_COMMON[7],
    IGNORE_COMMON[8],
    IGNORE_COMMON[9],
    IGNORE_COMMON[10],
    IGNORE_COMMON[11],
    // 0xcd6e13f7 → 0xb92fe925 swap-to-bridge (same as 2fd1/547dd6).
    // tx 0xc069e483ba3d7ccc57d24fc22dca8be3fe11084f1e20db05591ed42ed013d263
    [0xcd, 0x6e, 0x13, 0xf7],
];

const GMGN: [u8; 4] = [0x4d, 0x81, 0x9a, 0x2a];
const X39: [u8; 4] = [0x39, 0xec, 0xce, 0x49];
const SIGMA: [u8; 4] = [0x08, 0xc1, 0x28, 0x4c];
const UR_EXECUTE: [u8; 4] = [0x35, 0x93, 0x56, 0x4c];
const CAF_EIS: [u8; 4] = [0x04, 0xe4, 0x5a, 0xaf];
const CAF_MULTICALL: [u8; 4] = [0xac, 0x96, 0x50, 0xd8];
const V2_ETH_FOR_TOKENS_FOT: [u8; 4] = [0xb6, 0xf9, 0xde, 0x95];
const V2_TOKENS_FOR_ETH_FOT: [u8; 4] = [0x79, 0x1a, 0xc9, 0x47];
const V2_ETH_FOR_TOKENS: [u8; 4] = [0x7f, 0xf3, 0x6a, 0xb5];
const V2_TOKENS_FOR_ETH: [u8; 4] = [0x18, 0xcb, 0xaf, 0xe5];
const V2_TOKENS_FOR_TOKENS: [u8; 4] = [0x38, 0xed, 0x17, 0x39];
const FCD6_BUY_ETH: [u8; 4] = [0xde, 0x15, 0x91, 0x48];
const FCD6_SELL: [u8; 4] = [0xf9, 0x9d, 0xf3, 0xd4];
const D41C_BUY: [u8; 4] = [0xd6, 0xfe, 0xbd, 0xe8];
const EB3F_BUY: [u8; 4] = [0xcc, 0xe7, 0xec, 0x13];
const DAG_SWAP_TO: [u8; 4] = [0x0c, 0x30, 0x7f, 0x76];
const LAUNCH_AND_BUY_E33E: [u8; 4] = [0xf8, 0x5f, 0x8e, 0x41];
const LAUNCH_TOKEN_6863: [u8; 4] = [0x68, 0x63, 0x99, 0xcb];
const LAUNCH_7515: [u8; 4] = [0x75, 0x15, 0x4d, 0x70];
const STEPS_ROUTER: [u8; 4] = [0x54, 0x92, 0x99, 0xb8];
const BOT_1DCD: [u8; 4] = [0x1d, 0xcd, 0x4d, 0xad];
const PANCAKE_EIS_56B2: [u8; 4] = [0x41, 0x4b, 0xf3, 0x89];

pub const L3A13: Address = address!("3a1345bc81e8479438234826f52e885f6817e4ef");
pub const L2FD1: Address = address!("2fd1887e5d99014cb0b8884f06560ed20d65003d");
pub const L4D96: Address = address!("4d9644d05fe2123b4eafa8d7fd31b0ea430726f3");
pub const D20: Address = address!("d20dd65c55188862eaa022009102d2438a8691d6");
pub const L547DD6: Address = address!("547dd6e4b0296446837d15776e1d9318ba20824f");
pub const L80C9: Address = address!("80c9faf6ee0538f7a11be306e73b365bb092b56f");
pub const L40E56: Address = address!("40e56fa7759c1bdc67764fcd76c8ee7bc9486c08");
pub const LE90C: Address = address!("e90c0a6c84125e82b1f8f5f3167953e73338f964");
const AXIOM: [u8; 4] = [0x3e, 0x0f, 0x9c, 0x3c];

/// Track A leader. 100 % x39. `0xcd6e13f7` → 0xb92fe925… is the swap-to-bridge multicall
/// also on 2fd1/547dd6 (phase 2 classifies it as ignore with evidence).
pub static T_3A13: Table = Table {
    tag: "3a13",
    leader: L3A13,
    tape: "leader_3a13_30d.jsonl",
    swap: &[X39],
    pending: &[],
    ignore: &IGNORE_3A13,
};

pub static T_2FD1: Table = Table {
    tag: "2fd1",
    leader: L2FD1,
    tape: "leader_2fd1_30d.jsonl",
    swap: &[SIGMA, X39, GMGN, FCD6_BUY_ETH, FCD6_SELL, D41C_BUY],
    pending: &[],
    ignore: &IGNORE_2FD1,
};

pub static T_4D96: Table = Table {
    tag: "4d96",
    leader: L4D96,
    tape: "leader_4d96_30d.jsonl",
    swap: &[GMGN],
    pending: &[],
    ignore: &IGNORE_BATCH_3F43,
};

pub static T_D20: Table = Table {
    tag: "d20dd65",
    leader: D20,
    tape: "leader_d20dd65_30d.jsonl",
    swap: &[GMGN],
    pending: &[],
    ignore: &IGNORE_BATCH_3F43,
};

pub static T_547DD6: Table = Table {
    tag: "547dd6",
    leader: L547DD6,
    tape: "leader_547dd6_30d.jsonl",
    swap: &[
        UR_EXECUTE,
        CAF_EIS,
        CAF_MULTICALL,
        GMGN,
        V2_ETH_FOR_TOKENS_FOT,
        V2_TOKENS_FOR_ETH_FOT,
        V2_ETH_FOR_TOKENS,
        V2_TOKENS_FOR_ETH,
        V2_TOKENS_FOR_TOKENS,
        DAG_SWAP_TO,
        LAUNCH_AND_BUY_E33E,
    ],
    pending: &[],
    ignore: &IGNORE_547DD6,
};

pub static T_80C9: Table = Table {
    tag: "80c9",
    leader: L80C9,
    tape: "leader_80c9_sent.jsonl",
    swap: &[
        GMGN,
        X39,
        CAF_EIS,
        SIGMA,
        UR_EXECUTE,
        STEPS_ROUTER,
        BOT_1DCD,
        EB3F_BUY,
        LAUNCH_TOKEN_6863,
        PANCAKE_EIS_56B2,
        LAUNCH_7515,
    ],
    pending: &[],
    ignore: &IGNORE_COMMON,
};

pub static IGNORE_40E56: [[u8; 4]; 19] = [
    // IGNORE_COMMON (12) + extras (7). Repeat the IGNORE_COMMON bytes explicitly
    // so the table stays 'static without a runtime concat.
    EMPTY,
    [0x49, 0x29, 0x0c, 0x1c],
    [0x2e, 0x1a, 0x7d, 0x4d],
    [0xa9, 0x05, 0x9c, 0xbb],
    [0x09, 0x5e, 0xa7, 0xb3],
    [0x87, 0x20, 0x1b, 0x41],
    [0x17, 0x94, 0x95, 0x8f],
    [0xa3, 0x44, 0x3f, 0xaa],
    [0x09, 0x2e, 0x8f, 0xa4],
    [0x01, 0x93, 0xb9, 0xfc],
    [0x3f, 0xb1, 0x75, 0x19],
    [0xd5, 0x05, 0xac, 0xcf],
    [0x05, 0x3a, 0x64, 0xe7],
    [0x1f, 0xff, 0x99, 0x1f],
    [0x5b, 0xf4, 0x6e, 0x37],
    [0xe2, 0x1f, 0xd0, 0xe9],
    [0xdb, 0x61, 0xc7, 0x6e],
    [0x16, 0x1a, 0xc2, 0x1f],
    [0x52, 0x6c, 0xc7, 0xa7],
];

/// 0x7b939232 → Across SpokePool 0xd29c85f1… (WETH in, depositor=recipient=e90c).
/// Samples 0x5ccd923c…, 0xc0178cb9…. Same spoke as 547dd6 depositNative.
const E90C_MISC_IGNORE: [u8; 4] = [0x7b, 0x93, 0x92, 0x32];

pub static IGNORE_E90C: [[u8; 4]; 13] = [
    EMPTY,
    [0x49, 0x29, 0x0c, 0x1c],
    [0x2e, 0x1a, 0x7d, 0x4d],
    [0xa9, 0x05, 0x9c, 0xbb],
    [0x09, 0x5e, 0xa7, 0xb3],
    [0x87, 0x20, 0x1b, 0x41],
    [0x17, 0x94, 0x95, 0x8f],
    [0xa3, 0x44, 0x3f, 0xaa],
    [0x09, 0x2e, 0x8f, 0xa4],
    [0x01, 0x93, 0xb9, 0xfc],
    [0x3f, 0xb1, 0x75, 0x19],
    [0xd5, 0x05, 0xac, 0xcf],
    E90C_MISC_IGNORE,
];

pub static T_E90C: Table = Table {
    tag: "e90c",
    leader: LE90C,
    tape: "leader_e90c_30d.jsonl",
    swap: &[UR_EXECUTE],
    // B1-arms §2.6 / UR decoder design out-of-scope: Metamask-style 0xf5307745…,
    // EIP-7702 self-calls to the leader, and two one-off routers with no venue arm.
    pending: &[
        [0xe9, 0xae, 0x5c, 0x53],
        [0x5f, 0x57, 0x55, 0x29],
        [0x5f, 0x3b, 0xd1, 0xc8],
        [0xb6, 0xb5, 0x5f, 0x25],
    ],
    ignore: &IGNORE_E90C,
};

pub static T_40E56: Table = Table {
    tag: "40e56",
    leader: L40E56,
    tape: "leader_40e56_30d.jsonl",
    swap: &[X39, AXIOM, GMGN, UR_EXECUTE],
    pending: &[
        [0xcc, 0xe7, 0xec, 0x13],
        [0x6a, 0x27, 0x24, 0x62],
        [0xca, 0x76, 0x58, 0x8f],
        [0xc7, 0x3a, 0x2d, 0x60],
        [0xcd, 0x6e, 0x13, 0xf7],
        [0xd4, 0xc3, 0x28, 0x40],
        [0x60, 0x9e, 0xa0, 0x81],
        [0x66, 0xf6, 0x58, 0xe9],
        [0x35, 0x9a, 0x23, 0xfc],
        [0x20, 0x65, 0x1d, 0x5d],
    ],
    ignore: &IGNORE_40E56,
};

#[cfg(test)]
mod tests {
    use super::*;

    /// Track A gate. Reference values from the 2026-09-08 22:39Z pull (Evidence — 3a13);
    /// pin the committed tape's observed values and explain any delta in the commit.
    /// The three `None`s are the completeness rule: any of them non-zero means an x39
    /// shape Task 5 did not classify — fix the decoder, do not widen the table.
    #[test]
    fn census_3a13_pins() {
        // Explicitly caps off: these pins are the swapper-without-kind-3 shape.
        if !has_tape(T_3A13.tape) {
            return;
        }
        let o = crate::encode::with_caps(crate::encode::SwapperCaps::default(), || census(&T_3A13));
        assert_eq!(o.swap_txs, 1999);
        assert_eq!(
            o.by_selector["0x39ecce49"],
            (1274, 725),
            "x39 exact / reasoned"
        );
        assert_eq!(o.exact, 1274);
        assert_eq!(
            o.reasons.get("curve_hop_b1").copied(),
            Some(702),
            "Pons routes — caps on (Task 21) flips these to Exact; see the caps-on census below"
        );
        assert_eq!(
            o.reasons.get("foreign_venue").copied(),
            Some(23),
            "inners the swapper cannot execute"
        );
        assert_eq!(o.reasons.get("no_pool_in_calldata"), None);
        assert_eq!(o.reasons.get("unknown_op"), None);
        assert_eq!(o.reasons.get("token_mismatch"), None);
        assert_eq!(o.reasons.get("unpinned"), None);
        assert_eq!(o.pending_txs, 0, "0xcd6e13f7 → ignore (was pending 1)");
        assert_eq!(o.ignore_txs, 34);
    }

    /// Track A, caps on (`MIRROR_SWAPPER_PONS_CURVE=1` on the box): the Pons routes fire
    /// as kind-3 hops. 702 of the 704 `curve_hop_b1` rows flip to Exact; the other two
    /// (0x15d0f0a4…, 0xa9533323…) are `curve → 0x676f… → WETH` sells whose second inner
    /// is foreign, so they join `foreign_venue` (23 → 25). `curve_hop_b1` is gone and
    /// `foreign_venue` is the only reason left. Per-thread override: the caps-off pins
    /// above are unaffected even when the two tests run concurrently.
    #[test]
    fn census_3a13_with_curve_caps_fires_the_curve_routes() {
        if !has_tape(T_3A13.tape) {
            return;
        }
        crate::encode::with_caps(
            crate::encode::SwapperCaps {
                pons_curve: true,
                resolve: false,
            },
            || {
                let o = census(&T_3A13);
                assert_eq!(o.swap_txs, 1999);
                assert_eq!(
                    o.reasons.get("curve_hop_b1"),
                    None,
                    "every fireable Pons route is Exact with kind 3"
                );
                assert_eq!(o.by_selector["0x39ecce49"].0, 1974);
                assert_eq!(o.exact, 1974);
                assert_eq!(
                    o.reasons.get("foreign_venue").copied(),
                    Some(25),
                    "the only reason left: 23 + the two curve→0x676f sells"
                );
                assert_eq!(o.reasons.len(), 1);
                assert_eq!(o.pending_txs, 0);
            },
        );
    }

    /// Refreshed 2026-09-09 tape, then 2026-09-20 stock denylist: three x39
    /// Exact rows whose end token is a Robinhood stock (`STOCK_QUOTES`) are
    /// `token_mismatch` (never a meme). Do not chase that count down.
    #[test]
    fn census_2fd1_pins() {
        if !has_tape(T_2FD1.tape) {
            return;
        }
        let o = census(&T_2FD1);
        assert_eq!(
            o.swap_txs, 2908,
            "2837 sigma + 61 x39 + 7 gmgn + 3 foreign = 2908"
        );
        assert_eq!(o.by_selector["0x08c1284c"], (1306, 1531));
        assert_eq!(o.by_selector["0x39ecce49"], (40, 21));
        assert_eq!(o.by_selector["0xde159148"], (0, 1));
        assert_eq!(o.by_selector["0xf99df3d4"], (0, 1));
        assert_eq!(o.by_selector["0xd6febde8"], (0, 1));
        assert_eq!(o.exact, 1353);
        assert_eq!(o.reasons.get("curve_hop_b1").copied(), Some(1508));
        assert_eq!(
            o.reasons.get("foreign_venue").copied(),
            Some(23),
            "20 + 3 fcd6/d41c trades (Task 16)"
        );
        assert_eq!(
            o.reasons.get("unpinned").copied(),
            Some(3),
            "sigma 0x08/0x09 limit variants only; 0xf99df3d4 is foreign_venue (Task 16)"
        );
        assert_eq!(o.pending_txs, 0);
        assert_eq!(o.reasons.get("no_factory_match"), None);
        assert_eq!(o.reasons.get("unknown_op"), None);
        assert_eq!(o.reasons.get("token_mismatch").copied(), Some(21));
    }

    #[test]
    fn census_4d96_pins() {
        if !has_tape(T_4D96.tape) {
            return;
        }
        let o = census(&T_4D96);
        assert_eq!(o.by_selector["0x4d819a2a"], (5242, 0));
        assert_eq!(o.swap_txs, 5242);
        assert_eq!(o.pending_txs, 0);
        // tape 5306 rows: 5242 gmgn + 28 transfer(a9059cbb) + 18 plain-value (empty input)
        // + 11 bridge 49290c1c + 3 batchTransferNative + 2 batchTransferToken (+ 2 extra ignore)
        assert_eq!(o.ignore_txs, 64);
    }

    #[test]
    fn census_d20_pins() {
        if !has_tape(T_D20.tape) {
            return;
        }
        let o = census(&T_D20);
        assert_eq!(o.by_selector["0x4d819a2a"], (3659, 0));
        assert_eq!(o.swap_txs, 3659);
        assert_eq!(o.pending_txs, 0);
        // tape 3670 rows: 3659 gmgn + 8 plain-value + 2 batchTransferNative + 1 batchTransferToken
        assert_eq!(o.ignore_txs, 11);
    }

    #[test]
    fn census_547dd6_pins() {
        if !has_tape(T_547DD6.tape) {
            return;
        }
        let o = census(&T_547DD6);
        assert_eq!(o.by_selector["0x3593564c"].0, 6809);
        assert_eq!(o.by_selector["0x04e45aaf"].0, 1655);
        assert_eq!(o.by_selector["0xac9650d8"].0, 1564);
        assert_eq!(o.by_selector["0x4d819a2a"].0, 464);
        assert_eq!(
            o.by_selector["0xb6f9de95"],
            (58, 0),
            "V2 ETH→tokens (FoT); Task 15"
        );
        assert_eq!(
            o.by_selector["0x791ac947"],
            (51, 0),
            "V2 tokens→ETH (FoT); Task 15"
        );
        assert_eq!(o.by_selector["0x0c307f76"], (0, 4));
        assert_eq!(o.by_selector["0xf85f8e41"], (2, 1));
        assert_eq!(o.reasons.get("launch_without_pool").copied(), Some(1));
        assert_eq!(o.reasons.get("no_pool_in_calldata").copied(), Some(4));
        assert_eq!(o.exact, 10603);
        assert_eq!(o.pending_txs, 0);
    }

    #[test]
    fn census_80c9_pins() {
        let o = census(&T_80C9);
        assert_eq!(o.by_selector["0x08c1284c"], (10, 0));
        assert_eq!(o.by_selector["0x39ecce49"], (458, 32));
        assert_eq!(o.by_selector["0x4d819a2a"].0, 276);
        assert_eq!(
            o.by_selector["0x3593564c"],
            (3, 0),
            "UR 8876 ×1 + UR2 53bf ×2; Task 17"
        );
        assert_eq!(o.by_selector["0x549299b8"], (4, 0), "steps router; Task 17");
        assert_eq!(o.by_selector["0x1dcd4dad"], (0, 2));
        assert_eq!(o.by_selector["0xcce7ec13"], (0, 1));
        assert_eq!(o.by_selector["0x686399cb"], (0, 3));
        assert_eq!(o.by_selector["0x414bf389"], (0, 1));
        assert_eq!(o.by_selector["0x75154d70"], (0, 1));
        assert_eq!(
            o.reasons.get("curve_hop_b1").copied(),
            Some(6),
            "x39 Pons 0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e only"
        );
        assert_eq!(
            o.reasons.get("foreign_venue").copied(),
            Some(27),
            "x39 inners 0xd4ccbfa37e2f35611b3042e4096ad7a3459bd007 / \
             0x26605f322f7ff986f381bb9a6e3f5dab0beaeb09 / \
             0x46ad6f53a3c26c8027826e2104cf0595b7b24d40 (26) + eb3f 0xcce7ec13 (1)"
        );
        assert_eq!(o.reasons.get("no_pool_in_calldata"), None);
        assert_eq!(o.reasons.get("no_factory_match").copied(), Some(1));
        assert_eq!(o.reasons.get("launch_without_pool").copied(), Some(4));
        assert_eq!(o.pending_txs, 0);
    }

    #[test]
    fn census_e90c_pins() {
        if !has_tape(T_E90C.tape) {
            return;
        }
        let o = census(&T_E90C);
        assert_eq!(o.swap_txs, 3285);
        assert_eq!(o.by_selector["0x3593564c"], (3283, 2));
        assert_eq!(o.exact, 3283);
        assert_eq!(o.reasons.get("token_mismatch").copied(), Some(2));
        assert_eq!(o.reasons.get("no_factory_match"), None);
        assert_eq!(o.reasons.get("unknown_op"), None);
        assert_eq!(o.pending_txs, 110);
    }

    #[test]
    fn census_40e56_pins() {
        if !has_tape(T_40E56.tape) {
            return;
        }
        crate::encode::with_caps(
            crate::encode::SwapperCaps {
                pons_curve: true,
                resolve: false,
            },
            || {
                let o = census(&T_40E56);
                assert_eq!(o.by_selector["0x4d819a2a"], (179, 0));
                assert_eq!(o.by_selector["0x3593564c"], (5, 5));
                assert_eq!(o.by_selector["0x3e0f9c3c"], (377, 1171));
                assert_eq!(o.by_selector["0x39ecce49"], (5773, 666));
                assert_eq!(o.exact, 6334);
                assert_eq!(o.reasons.get("foreign_venue").copied(), Some(388));
                assert_eq!(o.reasons.get("no_pool_in_calldata").copied(), Some(618));
                assert_eq!(o.reasons.get("token_mismatch").copied(), Some(5));
                assert_eq!(o.reasons.get("unknown_op").copied(), Some(831));
                assert!(o.reasons.get("unpinned").is_none());
            },
        );
    }
}
