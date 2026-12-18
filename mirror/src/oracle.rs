//! Receipt oracle (test-only). Ground truth for decoders comes from committed
//! receipts (`testdata/receipts/<tag>.jsonl`, pulled by `scripts/pull_receipts.py`),
//! never from the decoder's own output. `cargo test` never touches RPC.

use crate::sigma_grammar::{self, Op};
use crate::types::{is_funding_asset, Hop, POOL_MANAGER};
use alloy::primitives::{b256, keccak256, Address, B256, I256, U256};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// Same hash as `reconcile::TRANSFER_TOPIC` (kept there as a `&str`).
pub const TOPIC_TRANSFER: B256 =
    b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");
pub const TOPIC_V2_SWAP: B256 =
    b256!("d78ad95fa46c994b6551d0da85fc275fe613ce37657fb8d5e3d130840159d822");
pub const TOPIC_V3_SWAP: B256 =
    b256!("c42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67");
pub const TOPIC_V4_SWAP: B256 =
    b256!("40e9cecb9f5f1f1c5b9c97dec2917b7ee92e57ba5563708daca94dd84ad7112f");
pub const TOPIC_CURVE_BUY: B256 =
    b256!("ec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455");
pub const TOPIC_CURVE_SELL: B256 =
    b256!("8113d738abdcb6b38357e9d53a54a7157861a09031b453651f0fe7fe151f59df");
/// Sigma router `SigmaSwap` event: `topics[2]` / `topics[3]` = tokenIn / tokenOut.
/// Hash verified against the committed receipts (2fd1 / 80c9 Sigma rows).
pub const TOPIC_SIGMA_SWAP: B256 =
    b256!("a016669a40ed038897e4e29aeba4533a68951c661ae5d4f310ee8f22617d61b7");

#[derive(Debug, Clone)]
pub struct Log {
    pub address: Address,
    pub topics: Vec<B256>,
}

/// One receipt; the map key in `load_receipts` is its tx hash.
#[derive(Debug, Clone)]
pub struct Receipt {
    pub status: bool,
    pub block: u64,
    pub logs: Vec<Log>,
}

pub fn has_receipts(tag: &str) -> bool {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("testdata/receipts/{tag}.jsonl"))
        .is_file()
}

pub fn load_receipts(tag: &str) -> HashMap<B256, Receipt> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("testdata/receipts/{tag}.jsonl"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("{} — run scripts/pull_receipts.py", path.display()));
    let mut out = HashMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        let tx_hash: B256 = v["tx_hash"].as_str().unwrap().parse().unwrap();
        let logs = v["logs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| Log {
                address: l["address"].as_str().unwrap().parse().unwrap(),
                topics: l["topics"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t.as_str().unwrap().parse().unwrap())
                    .collect(),
            })
            .collect();
        out.insert(
            tx_hash,
            Receipt {
                status: v["status"].as_bool().unwrap(),
                block: v["block"].as_u64().unwrap_or(0),
                logs,
            },
        );
    }
    out
}

fn topic_addr(t: &B256) -> Address {
    Address::from_slice(&t.as_slice()[12..])
}

#[derive(Debug, Clone, Default)]
pub struct Truth {
    pub sigma_tokens: Option<(Address, Address)>,
    /// Outermost-transfer rule: the *last* non-funding `Transfer` to the leader.
    /// Intermediate hop tokens go router → pool, never to the leader, so the last
    /// one delivered is the trade's output.
    pub token_received: Option<Address>,
    /// Outermost-transfer rule: the *first* non-funding `Transfer` from the leader —
    /// the token the leader put in.
    pub token_spent: Option<Address>,
    /// Every distinct non-funding token transferred to / from the leader. `check_token`
    /// refuses (`token: ambiguous`) when the relevant set has more than one entry,
    /// rather than silently trusting the outermost-transfer rule.
    pub received_tokens: BTreeSet<Address>,
    pub spent_tokens: BTreeSet<Address>,
    pub v2_pools: BTreeSet<Address>,
    pub v3_pools: BTreeSet<Address>,
    /// Number of `PoolManager.Swap` logs. Information only: hooks re-enter the
    /// manager and swap the same pool again, so this is not "one per hop".
    pub v4_swaps: usize,
    /// `topic1` (PoolId) of every `PoolManager.Swap` log. This is what a V4 hop is
    /// checked against.
    pub v4_pool_ids: BTreeSet<B256>,
    pub emitters: BTreeSet<Address>,
    pub curves: BTreeSet<Address>,
}

pub fn truth(r: &Receipt, leader: Address) -> Truth {
    let mut t = Truth::default();
    for l in &r.logs {
        t.emitters.insert(l.address);
        let Some(t0) = l.topics.first() else { continue };
        // `B256` consts are legal match patterns (FixedBytes derives structural PartialEq/Eq).
        match *t0 {
            TOPIC_V2_SWAP => {
                t.v2_pools.insert(l.address);
            }
            TOPIC_V3_SWAP => {
                t.v3_pools.insert(l.address);
            }
            TOPIC_V4_SWAP if l.address == POOL_MANAGER => {
                t.v4_swaps += 1;
                if let Some(id) = l.topics.get(1) {
                    t.v4_pool_ids.insert(*id);
                }
            }
            TOPIC_CURVE_BUY | TOPIC_CURVE_SELL => {
                t.curves.insert(l.address);
            }
            TOPIC_SIGMA_SWAP if l.topics.len() == 4 => {
                t.sigma_tokens = Some((topic_addr(&l.topics[2]), topic_addr(&l.topics[3])));
            }
            TOPIC_TRANSFER if l.topics.len() == 3 => {
                let from = topic_addr(&l.topics[1]);
                let to = topic_addr(&l.topics[2]);
                if is_funding_asset(l.address) {
                    continue;
                }
                if to == leader {
                    t.token_received = Some(l.address);
                    t.received_tokens.insert(l.address);
                }
                if from == leader {
                    t.spent_tokens.insert(l.address);
                    if t.token_spent.is_none() {
                        t.token_spent = Some(l.address);
                    }
                }
            }
            _ => {}
        }
    }
    t
}

/// The PoolId `MirrorSwapper._swapV4` will swap on for this hop, built exactly as
/// the contract builds its `PoolKey` (`validation/src/MirrorSwapper.sol:280-283`):
/// `(currency0, currency1) = tokenIn < tokenOut ? (tokenIn, tokenOut) : (tokenOut, tokenIn)`,
/// then `PoolKey(currency0, currency1, hop.fee, hop.tickSpacing, hop.hooks)`. The
/// contract does not rewrite WETH to native or back inside the key — the bridge
/// before the hop converts what it holds into `hop.tokenIn` — so the decoder's
/// choice of `address(0)` vs WETH is the currency that must match the receipt.
/// PoolId = `keccak256(abi.encode(key))`: five 32-byte words.
pub fn v4_pool_id(h: &Hop) -> B256 {
    let (c0, c1) = if h.token_in < h.token_out {
        (h.token_in, h.token_out)
    } else {
        (h.token_out, h.token_in)
    };
    let mut w = [0u8; 160];
    w[12..32].copy_from_slice(c0.as_slice());
    w[44..64].copy_from_slice(c1.as_slice());
    w[64..96].copy_from_slice(&U256::from(h.fee).to_be_bytes::<32>());
    w[96..128].copy_from_slice(&I256::try_from(h.tick_spacing).unwrap().to_be_bytes::<32>());
    w[140..160].copy_from_slice(h.hooks.as_slice());
    keccak256(w)
}

#[derive(Debug, Clone)]
pub struct Expect {
    pub token: Address,
    pub is_sell: bool,
    pub v2: BTreeSet<Address>,
    pub v3: BTreeSet<Address>,
    pub v4_pool_ids: BTreeSet<B256>,
    pub curves: usize,
}

/// Hop kinds → receipt evidence. gmgn `commandType` is a venue enum and `payer` is
/// the venue-specific target (copytrade design §7.2 table): 0 = constant-product
/// pool at `payer`, 1 = V3 pool at `payer`, 2 = V4 PoolKey, 27 = Pons curve at
/// `payer`. 5 and 12 are V3 pools at `payer` (receipt-verified: the `payer` is the
/// V3 `Swap` emitter, e.g. 80c9 `0x12bf3364…` payer `0x533afd6a…`). 3 is the B2
/// swapper curve kind. gmgn 6 is *not* mapped: on every sampled row its `payer` is
/// the token itself and the V2 pair that swapped is on a non-canonical factory.
/// Kinds the swapper cannot fire (`encode::fireable_command_type`) never reach the
/// pool checks — the sweep runs `check_token` only for those rows.
pub fn expect_from_hops(hops: &[Hop], token: Address, is_sell: bool) -> Expect {
    let mut e = Expect {
        token,
        is_sell,
        v2: BTreeSet::new(),
        v3: BTreeSet::new(),
        v4_pool_ids: BTreeSet::new(),
        curves: 0,
    };
    for h in hops {
        match h.command_type {
            0 => {
                e.v2.insert(h.payer);
            }
            1 | 5 | 12 => {
                e.v3.insert(h.payer);
            }
            2 => {
                e.v4_pool_ids.insert(v4_pool_id(h));
            }
            // 3 is fireable only under `encode::caps().pons_curve` (x39 emits it with the
            // quote normalised to native); 27 (gmgn Pons buy, `payer` = curve) stays
            // unfireable — mapping it to kind 3 needs the meme/quote orientation
            // (Track B). Both name one curve emitter in the receipt.
            3 | 27 => e.curves += 1,
            _ => {}
        }
    }
    e
}

fn push_v4(
    e: &mut Expect,
    addrs: &[Address],
    i: u8,
    o: u8,
    fee: u32,
    tick_spacing: i32,
    hooks: Address,
) {
    e.v4_pool_ids.insert(v4_pool_id(&Hop {
        command_type: 2,
        token_in: addrs[i as usize],
        token_out: addrs[o as usize],
        fee,
        tick_spacing,
        hooks,
        payer: Address::ZERO,
        pool_manager: POOL_MANAGER,
        execute_in_phase2: true,
    }));
}

fn push_ops(ops: &[Op], addrs: &[Address], e: &mut Expect) {
    for op in ops {
        match op {
            Op::V2 { pair, .. } => {
                e.v2.insert(*pair);
            }
            Op::V3 { pool, .. } | Op::V3Limit { pool, .. } => {
                e.v3.insert(*pool);
            }
            Op::V4 {
                i,
                o,
                fee,
                tick_spacing,
                hooks,
                ..
            }
            | Op::V4Limit {
                i,
                o,
                fee,
                tick_spacing,
                hooks,
                ..
            } => push_v4(e, addrs, *i, *o, *fee, *tick_spacing, *hooks),
            Op::Curve { .. } => e.curves += 1,
            Op::Sub(inner) => push_ops(inner, addrs, e),
            Op::Wrap { .. }
            | Op::Approve { .. }
            | Op::Pull { .. }
            | Op::FinishBuy { .. }
            | Op::FinishSell { .. }
            | Op::AddrModule { .. }
            | Op::Flap { .. } => {}
        }
    }
}

fn has_curve_only(ops: &[Op]) -> bool {
    ops.iter().any(|op| match op {
        Op::Curve { .. } => true,
        Op::Sub(inner) => has_curve_only(inner),
        _ => false,
    })
}

/// Token-only when receipt pool evidence is not derivable from inline calldata:
/// Flap / AddrModule / wrap-only with no inline V2/V3/V4 and no `Op::Curve`.
fn sigma_token_only(p: &sigma_grammar::Program) -> bool {
    let mut pools = Expect {
        token: Address::ZERO,
        is_sell: false,
        v2: BTreeSet::new(),
        v3: BTreeSet::new(),
        v4_pool_ids: BTreeSet::new(),
        curves: 0,
    };
    push_ops(&p.ops, &p.header.addrs, &mut pools);
    let verifiable = !pools.v2.is_empty() || !pools.v3.is_empty() || !pools.v4_pool_ids.is_empty();
    if verifiable || has_curve_only(&p.ops) {
        return false;
    }
    true
}

/// For Sigma rows the oracle runs on the parsed program, so B1 curve routes
/// (returned by the venue as `unadapted`) are still checked against the receipt.
pub fn expect_from_raw(p: &sigma_grammar::Program) -> Expect {
    let is_sell = !sigma_grammar::is_buy(p);
    let token = if is_sell {
        p.header.addrs[0]
    } else {
        p.header.addrs[1]
    };
    let mut e = Expect {
        token,
        is_sell,
        v2: BTreeSet::new(),
        v3: BTreeSet::new(),
        v4_pool_ids: BTreeSet::new(),
        curves: 0,
    };
    push_ops(&p.ops, &p.header.addrs, &mut e);
    e
}

/// Sigma oracle: full set equality on V2/V3/V4 pool dimensions and curve count.
/// Empty==empty is fine. Extra receipt V2 on Flap/AddrModule internals (see pinned
/// 2fd1 rows) is a known grammar gap — pinned, not skipped.
pub fn check_sigma(e: &Expect, t: &Truth) -> Result<(), String> {
    check_token(e, t)?;
    set_check("v2 pools", &e.v2, &t.v2_pools)?;
    set_check("v3 pools", &e.v3, &t.v3_pools)?;
    set_check("v4 pools", &e.v4_pool_ids, &t.v4_pool_ids)?;
    if e.curves != t.curves.len() {
        return Err(format!("curves: ours {} receipt {:?}", e.curves, t.curves));
    }
    Ok(())
}

/// Token identity only: the meme we decoded is the one the leader received (buy)
/// or spent (sell), per Transfer logs — or per `SigmaSwap` when present. On the
/// Transfer path the leader must have received (buy) / spent (sell) exactly one
/// distinct non-funding token; otherwise `token: ambiguous`.
pub fn check_token(e: &Expect, t: &Truth) -> Result<(), String> {
    let truth_token = match (t.sigma_tokens, e.is_sell) {
        (Some((tin, _)), true) => Some(tin),
        (Some((_, tout)), false) => Some(tout),
        (None, is_sell) => {
            let set = if is_sell {
                &t.spent_tokens
            } else {
                &t.received_tokens
            };
            if set.len() > 1 {
                return Err(format!(
                    "token: ambiguous — leader {} {set:?}, ours {:#x}",
                    if is_sell { "spent" } else { "received" },
                    e.token
                ));
            }
            if is_sell {
                t.token_spent
            } else {
                t.token_received
            }
        }
    };
    match truth_token {
        Some(tt) if tt == e.token => Ok(()),
        other => Err(format!("token: ours {:#x} receipt {other:?}", e.token)),
    }
}

fn set_check<T: Ord + std::fmt::Debug>(
    name: &str,
    ours: &BTreeSet<T>,
    receipt: &BTreeSet<T>,
) -> Result<(), String> {
    if ours == receipt {
        Ok(())
    } else {
        Err(format!("{name}: ours {ours:?} receipt {receipt:?}"))
    }
}

/// All assertions of spec §6.1 for a successful tx. Errors name the failing check.
pub fn check(e: &Expect, t: &Truth) -> Result<(), String> {
    check_token(e, t)?;
    set_check("v2 pools", &e.v2, &t.v2_pools)?;
    set_check("v3 pools", &e.v3, &t.v3_pools)?;
    set_check("v4 pools", &e.v4_pool_ids, &t.v4_pool_ids)?;
    if e.curves != t.curves.len() {
        return Err(format!("curves: ours {} receipt {:?}", e.curves, t.curves));
    }
    Ok(())
}

/// Open gmgn-venue findings for the operator, pinned so the sweep neither hides
/// them nor drowns in them: `(tag, tx hash, expected_contains)`. A pinned row must
/// fail `check` with a message containing `expected_contains` — the check name and
/// the full `ours {…}` set, so a *different* regression on the same row (another
/// pool, another token) is not masked. Pins are per `(tag, tx)` and cover every
/// Exact of a multi-trade tx. A listed row that passes, or fails with a message
/// not containing the pin, is a hard sweep failure ("pinned finding changed").
/// These are not oracle bugs. Resolve in Track B (Tasks 14–19). Do not add to this
/// list without a receipt-backed reason.
///
/// **Algebra-style pools behind ct-1 hops (11 rows, `v3 pools:`: 5 × 4d96 +
/// 6 × d20dd65).** The gmgn route carries a `commandType 1` hop whose `payer` is
/// one of
/// `0x2df63847be60e92505579038ef572f707df15016`,
/// `0x459b6f6f038cceffb6b10ad0d38c80a64ec70b04`,
/// `0x74ae6c0844424de30f0bb7268c0976cc2e45eec3`. Those pools emit
/// `Swap` topic `0x19b47279256b2a23a1665c810c8d55a1758940ee09377d4f8d26497a3577dc83`
/// (Algebra), not the V3 `Swap` topic. `map_hop` accepts ct 1, so this hop is
/// fired as kind 1: `_swapV3` calls `pool.swap` expecting `uniswapV3SwapCallback`;
/// an Algebra-style pool calls a different callback, so the fire reverts (or
/// worse). Track B: recognise the Algebra factory (CREATE2) and refuse the hop
/// with a reason, or add a swapper kind.
///
/// **Funding→funding row (1 row, `token:`).** 547dd6 `0x99a2c508…` is USDG → V4 →
/// WETH → unwrap → ETH; gmgn returned it as a trade with `token = USDG`. Such rows
/// should not be trades.
///
/// **Fireable today** (route entirely within `encode::fireable_command_type`, so
/// the swapper WOULD fire it — live-fire findings): the four all-ct-1 4d96 rows
/// `0xfd98b7d3…`, `0xd01fb56b…`, `0xbaafd1c1…`, `0x08bc2f59…`, and 547dd6
/// `0x99a2c508…` (ct 2). **Live-fire if ct 27 is ever mapped to kind 3 (Track B; Task
/// 21 deliberately did not)**: the other seven (4d96 `0xb78f4a71…` and the six d20dd65
/// rows) also carry a ct-27 curve hop, so `map_hop` refuses the whole route today,
/// with or without `MIRROR_SWAPPER_PONS_CURVE`. Pinned rows always get the full
/// `check` so the finding stays visible either way (the sweep's `cts=` line names
/// the hop kinds).
pub const ORACLE_KNOWN_FINDINGS: &[(&str, &str, &str)] = &[
    (
        "4d96",
        "0xfd98b7d3cdc195babaaadbfbb40134aaf8648e7164b0293751f4f930d5e54136",
        "v3 pools: ours {0x2df63847be60e92505579038ef572f707df15016, 0x38453c115607463ac284820ce959831042f3df4e, 0x52e65b17fb6e5ba00ed806f37afcd2daa50271ca}",
    ),
    (
        "4d96",
        "0xd01fb56b3cc0356361106336b9fec83abc3adfd89b846ab38e27d8eff0e7f646",
        "v3 pools: ours {0x2df63847be60e92505579038ef572f707df15016, 0xddcbba3666f578e3f09516f21ff85bfee859ab5e}",
    ),
    (
        "4d96",
        "0xbaafd1c115e63486c9a537835b4878a7727ce825ec6a486a502e1d231a354afb",
        "v3 pools: ours {0x459b6f6f038cceffb6b10ad0d38c80a64ec70b04, 0x52e65b17fb6e5ba00ed806f37afcd2daa50271ca}",
    ),
    (
        "4d96",
        "0x08bc2f592f5492df6993604f62a453123c60170d7a4b61827f055e6bef66c7ad",
        "v3 pools: ours {0x459b6f6f038cceffb6b10ad0d38c80a64ec70b04, 0x52e65b17fb6e5ba00ed806f37afcd2daa50271ca}",
    ),
    (
        "4d96",
        "0xb78f4a71f8b3c062ba44ce9f40279bff11f2d839d7e5349cd444f89049a85638",
        "v3 pools: ours {0x52e65b17fb6e5ba00ed806f37afcd2daa50271ca, 0x74ae6c0844424de30f0bb7268c0976cc2e45eec3}",
    ),
    (
        "d20dd65",
        "0x71defb31001fdc12f70d26efe7a7d0ed58980370027999d6d18d0de5897dcdc9",
        "v3 pools: ours {0x74ae6c0844424de30f0bb7268c0976cc2e45eec3}",
    ),
    (
        "d20dd65",
        "0x0fc1104bb30ea7e6010110cdda0f765582026c8440785e25d1769bde4891e315",
        "v3 pools: ours {0x74ae6c0844424de30f0bb7268c0976cc2e45eec3}",
    ),
    (
        "d20dd65",
        "0x45a317df0d41a270edb0041c8b28fd5ca2a9a4da678305f5068a23d3991edee0",
        "v3 pools: ours {0x52e65b17fb6e5ba00ed806f37afcd2daa50271ca, 0x74ae6c0844424de30f0bb7268c0976cc2e45eec3}",
    ),
    (
        "d20dd65",
        "0x771f29034cbc1da51fa63d91c9ffe24def2e4824d5907e8593406123601ff36e",
        "v3 pools: ours {0x52e65b17fb6e5ba00ed806f37afcd2daa50271ca, 0x74ae6c0844424de30f0bb7268c0976cc2e45eec3}",
    ),
    (
        "d20dd65",
        "0x9c918d783e7e15ac073a5257e890f86f8ed861b6d8e3876465b1251c57b7faaa",
        "v3 pools: ours {0x52e65b17fb6e5ba00ed806f37afcd2daa50271ca, 0x74ae6c0844424de30f0bb7268c0976cc2e45eec3}",
    ),
    (
        "d20dd65",
        "0x9953e920025557b5946a920a82e8abf38bda958035c9ad2fbe27a283e9de3304",
        "v3 pools: ours {0x52e65b17fb6e5ba00ed806f37afcd2daa50271ca, 0x74ae6c0844424de30f0bb7268c0976cc2e45eec3}",
    ),
    (
        "547dd6",
        "0x99a2c508b83f1469e8130e1ca1e4dc30b52c83c556b4a78258ddaa69d30fd56a",
        "token: ours 0x5fc5360d0400a0fd4f2af552add042d716f1d168 receipt None",
    ),
    (
        "2fd1",
        "0x89fa0443c69a76afeffe2902931c1355f2bf115b595230ca652259379d29df0d",
        "curves: ours 1 receipt {}",
    ),
    (
        "2fd1",
        "0x5df4f8603ff529f90475730f1d06cc44c404d338abdcbb5ab0ce70052a80cdc9",
        "curves: ours 1 receipt {}",
    ),
    (
        "2fd1",
        "0x98306a28831b70eb3c3c90480d91e1130a5897239cb69edcd604b48ac3a52c75",
        "curves: ours 1 receipt {}",
    ),
    (
        "2fd1",
        "0xa2000e0e8cb27d82fb42829922cc60b80b57f63a11c0819af24b6136ed4c3ab2",
        "v2 pools: ours {} receipt {0xcfad2a30a08e7073c773882a23e8adb4b37e6bf9}",
    ),
    (
        "2fd1",
        "0xfaab25578b2221d3f880985dd7d62a399d6ccc80d5b9f30b58ba6cb4c019c2d1",
        "v2 pools: ours {} receipt {0xcfad2a30a08e7073c773882a23e8adb4b37e6bf9}",
    ),
    (
        "2fd1",
        "0x005459c8e9ff2c5031307e6b800ebbd845ec262a56b6ffa68fb0fc33009c4329",
        "v2 pools: ours {} receipt {0x54cb47e2f760ac43037fb4b0a7699510716e4861}",
    ),
    (
        "2fd1",
        "0x157f91e007cd554021810688e373a77474859f725c33d955a325a293c882cb9c",
        "v2 pools: ours {} receipt {0xf877bf4264df41b5f05cf6cda34582226dc661db}",
    ),
    (
        "2fd1",
        "0x835ec41bfa298bb6fba2b6d0c2d8a41c450eb7b4e1d7048226279c1570b18416",
        "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
    ),
    (
        "2fd1",
        "0x944a9ba372e5171ac758711f5e48e1b565ce2f23d0ffa814e2ee9923e3ffb286",
        "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
    ),
    (
        "2fd1",
        "0xed7e1f3ae4f7531711ccd832cbb8ac41d13b782bc0fc1ae8ea2735c01c6355d2",
        "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
    ),
    (
        "2fd1",
        "0x2a6954f7f3fe3df37a6b20e3c8fca098412ec2dbf4b35d6c052ba1ac657b2180",
        "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
    ),
    (
        "2fd1",
        "0x957bdfab6bfc2646c1f16d0ce529e21a6b9e39717695193b72dd7fe28d9e87bd",
        "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
    ),
    (
        "2fd1",
        "0xdd2b1dfec7a24ec55f00ee729c9bee6aab0d8b0666670121fbbee456d4ab7358",
        "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
    ),
    (
        "2fd1",
        "0x8eadd3abccb475b273ec03c7c67e9a7c08edce32cebfd563640e429ab2686300",
        "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
    ),
    (
        "2fd1",
        "0xb63cba6f18027edbc12e56a51b873583543d7acce803fecadd865e86d03d9c56",
        "curves: ours 1 receipt {}",
    ),
    (
        "2fd1",
        "0x15d009b2cefac9c1cf74fc8b0f696926393f84b2d214a8f0f0c87c7799dd5dac",
        "curves: ours 1 receipt {}",
    ),
    (
        "547dd6",
        "0x92098188c3f1a2d375d9746062cfe5518fa4c6f42a957c6cb6b4162f9df839b5",
        "token: ours 0x5fc5360d0400a0fd4f2af552add042d716f1d168 receipt None",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::address;
    use std::str::FromStr;

    const LEADER_2FD1: Address = address!("2fd1887e5d99014cb0b8884f06560ed20d65003d");
    const LEADER_80C9: Address = address!("80c9faf6ee0538f7a11be306e73b365bb092b56f");

    /// What one sweep of a committed tape produced. Every field is pinned per tape
    /// to the observed value — these are pins, not lower bounds — so a decoder or
    /// receipt change that moves a single row shows up, and a re-pin is one edit
    /// with the commit message carrying the reason.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Counts {
        /// Sigma rows checked via `expect_from_raw`. Track A: always 0.
        sigma: usize,
        /// Fireable Exacts (all hops in `encode::fireable_command_type`) that passed
        /// the full `check`.
        exact: usize,
        /// Exacts with a hop kind `map_hop` refuses (gmgn 5/6/13/26/27…): never fired
        /// today, `check_token` only.
        unfireable: usize,
        /// `ORACLE_KNOWN_FINDINGS` rows failing exactly as recorded.
        pinned: usize,
        /// Exacts whose leader tx reverted on chain: skipped and counted.
        failed_txs_skipped: usize,
        /// Tape rows with no committed receipt (any venue, any decode result).
        no_receipt: usize,
        /// Rows without a receipt that decode to a fireable Exact — these escape the
        /// oracle entirely. Their hashes are printed by the sweep.
        no_receipt_fireable: usize,
    }

    #[derive(Debug, Default)]
    struct SweepFloors {
        exact_by_venue: std::collections::BTreeMap<String, usize>,
        exact_by_selector: std::collections::BTreeMap<String, usize>,
    }

    fn venue_label(v: crate::types::VenueId) -> &'static str {
        match v {
            crate::types::VenueId::Gmgn => "gmgn",
            crate::types::VenueId::Pons => "pons",
            crate::types::VenueId::E492 => "e492",
            crate::types::VenueId::Ur => "ur",
            crate::types::VenueId::Axiom => "axiom",
            crate::types::VenueId::Instant => "instant",
            crate::types::VenueId::X39 => "x39",
            crate::types::VenueId::Sigma => "sigma",
            crate::types::VenueId::Ff49 => "ff49",
            crate::types::VenueId::Misc => "misc",
            crate::types::VenueId::V2Router => "v2_router",
            crate::types::VenueId::Patched => "patched",
            crate::types::VenueId::Vault => "vault",
        }
    }

    fn sel_hex(s: [u8; 4]) -> String {
        format!("0x{}", alloy::primitives::hex::encode(s))
    }

    #[test]
    fn expect_from_raw_ca16_names_two_v3_pools_and_meme_token() {
        let raw = include_bytes!("../testdata/sigma_ca16_two_v3.bin");
        let p = sigma_grammar::parse(raw).unwrap();
        let e = expect_from_raw(&p);
        assert!(!e.is_sell);
        assert!(e.token.as_slice().starts_with(&[0xe8, 0xf0, 0x34, 0xe2]));
        assert_eq!(e.v2.len(), 0);
        assert_eq!(e.v3.len(), 2);
        assert!(e
            .v3
            .contains(&address!("ddcbba3666f578e3f09516f21ff85bfee859ab5e")));
        assert_eq!(e.v4_pool_ids.len(), 0);
        assert_eq!(e.curves, 0);
    }

    #[test]
    fn expect_from_raw_curve_buy_names_one_curve() {
        let raw = include_bytes!("../testdata/sigma_curve_buy_db5f.bin");
        let p = sigma_grammar::parse(raw).unwrap();
        let e = expect_from_raw(&p);
        assert!(!e.is_sell);
        assert_eq!(e.curves, 1);
        assert!(e.v2.is_empty() && e.v3.is_empty() && e.v4_pool_ids.is_empty());
        assert!(!sigma_token_only(&p), "B1 curve routes get check_sigma");
    }

    #[test]
    fn check_sigma_v4_hook_pool_id_equals_receipt() {
        if !has_receipts("2fd1") || !crate::coverage::has_tape("leader_2fd1_30d.jsonl") {
            return;
        }
        let r = load_receipts("2fd1");
        let h =
            B256::from_str("0x060e84ee55c5d234fe307d03d8edf948521cecfc1255f9c518e93c9f082bb0da")
                .unwrap();
        let f = tape_rows("leader_2fd1_30d.jsonl")
            .into_iter()
            .find(|x| x.tx_hash == h)
            .unwrap();
        let p = sigma_grammar::parse(&f.input).unwrap();
        let e = expect_from_raw(&p);
        let t = truth(&r[&h], f.from);
        check_sigma(&e, &t).unwrap();
    }

    /// All 14 pinned 2fd1 Sigma rows: 3 non-Pons module-0x06 curves + 11 Flap/Addr extra V2.
    #[test]
    fn census_2fd1_pins() {
        if !has_receipts("2fd1") || !crate::coverage::has_tape("leader_2fd1_30d.jsonl") {
            return;
        }
        let r = load_receipts("2fd1");
        let tape = tape_rows("leader_2fd1_30d.jsonl");
        for (h, expected) in [
            (
                "0x89fa0443c69a76afeffe2902931c1355f2bf115b595230ca652259379d29df0d",
                "curves: ours 1 receipt {}",
            ),
            (
                "0x5df4f8603ff529f90475730f1d06cc44c404d338abdcbb5ab0ce70052a80cdc9",
                "curves: ours 1 receipt {}",
            ),
            (
                "0x98306a28831b70eb3c3c90480d91e1130a5897239cb69edcd604b48ac3a52c75",
                "curves: ours 1 receipt {}",
            ),
            (
                "0xa2000e0e8cb27d82fb42829922cc60b80b57f63a11c0819af24b6136ed4c3ab2",
                "v2 pools: ours {} receipt {0xcfad2a30a08e7073c773882a23e8adb4b37e6bf9}",
            ),
            (
                "0xfaab25578b2221d3f880985dd7d62a399d6ccc80d5b9f30b58ba6cb4c019c2d1",
                "v2 pools: ours {} receipt {0xcfad2a30a08e7073c773882a23e8adb4b37e6bf9}",
            ),
            (
                "0x005459c8e9ff2c5031307e6b800ebbd845ec262a56b6ffa68fb0fc33009c4329",
                "v2 pools: ours {} receipt {0x54cb47e2f760ac43037fb4b0a7699510716e4861}",
            ),
            (
                "0x157f91e007cd554021810688e373a77474859f725c33d955a325a293c882cb9c",
                "v2 pools: ours {} receipt {0xf877bf4264df41b5f05cf6cda34582226dc661db}",
            ),
            (
                "0x835ec41bfa298bb6fba2b6d0c2d8a41c450eb7b4e1d7048226279c1570b18416",
                "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
            ),
            (
                "0x944a9ba372e5171ac758711f5e48e1b565ce2f23d0ffa814e2ee9923e3ffb286",
                "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
            ),
            (
                "0xed7e1f3ae4f7531711ccd832cbb8ac41d13b782bc0fc1ae8ea2735c01c6355d2",
                "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
            ),
            (
                "0x2a6954f7f3fe3df37a6b20e3c8fca098412ec2dbf4b35d6c052ba1ac657b2180",
                "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
            ),
            (
                "0x957bdfab6bfc2646c1f16d0ce529e21a6b9e39717695193b72dd7fe28d9e87bd",
                "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
            ),
            (
                "0xdd2b1dfec7a24ec55f00ee729c9bee6aab0d8b0666670121fbbee456d4ab7358",
                "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
            ),
            (
                "0x8eadd3abccb475b273ec03c7c67e9a7c08edce32cebfd563640e429ab2686300",
                "v2 pools: ours {} receipt {0x9ca71382783c567b2f0f8fa3f8bb481c398223ca}",
            ),
        ] {
            let h = B256::from_str(h).unwrap();
            let f = tape.iter().find(|x| x.tx_hash == h).unwrap();
            let p = sigma_grammar::parse(&f.input).unwrap();
            let e = expect_from_raw(&p);
            let t = truth(&r[&h], f.from);
            let msg = check_sigma(&e, &t).unwrap_err();
            assert!(
                msg.contains(expected),
                "{h:#x}: expected `{expected}`, got `{msg}`"
            );
            assert!(known_2fd1_pin(h).is_some_and(|pin| msg.contains(pin)));
        }
    }

    fn known_2fd1_pin(hash: B256) -> Option<&'static str> {
        ORACLE_KNOWN_FINDINGS
            .iter()
            .find(|(t, h, _)| *t == "2fd1" && B256::from_str(h).unwrap() == hash)
            .map(|(_, _, expected)| *expected)
    }

    #[test]
    fn curve_buy_truth_names_meme_and_curve() {
        if !has_receipts("2fd1") {
            return;
        }
        let r = load_receipts("2fd1");
        let h =
            B256::from_str("0xdb5f6bcf408da7c3fa198571013a2447801f0f6d07e0d530c547f6f47e317bc3")
                .unwrap();
        let t = truth(&r[&h], LEADER_2FD1);
        assert_eq!(
            t.sigma_tokens,
            Some((
                Address::ZERO,
                address!("a4b2abe91b90a67b6af3f19d9e5e9717b8e30520")
            ))
        );
        assert_eq!(
            t.token_received,
            Some(address!("a4b2abe91b90a67b6af3f19d9e5e9717b8e30520"))
        );
        assert_eq!(t.curves.len(), 1);
        assert!(t
            .curves
            .contains(&address!("8d4548b7098655131205107c2caaa57ad9dc1e4b")));
        assert!(t.v3_pools.is_empty() && t.v2_pools.is_empty() && t.v4_swaps == 0);
    }

    #[test]
    fn v4_sell_truth_records_pool_manager_swap_and_emitters() {
        if !has_receipts("2fd1") {
            return;
        }
        let r = load_receipts("2fd1");
        let h =
            B256::from_str("0xd2c9cc838c9a575d531c3312ee29b99f226d8a7f8cf1ec7b413c83223dbc7427")
                .unwrap();
        let t = truth(&r[&h], LEADER_2FD1);
        assert_eq!(t.v4_swaps, 1);
        assert!(t
            .emitters
            .contains(&address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044")));
        assert_eq!(
            t.sigma_tokens.unwrap().0,
            address!("33aa190de50a8b02e5bb80d1bfef39b2d0fc4152")
        );
        assert_eq!(
            t.token_spent,
            Some(address!("33aa190de50a8b02e5bb80d1bfef39b2d0fc4152"))
        );
    }

    /// 0xca16… is an 80c9 Sigma buy (WETH → SPY → meme over two V3 pools), so it lives
    /// in the 80c9 receipts, not 2fd1's.
    #[test]
    fn ca16_check_catches_the_wrong_token_and_a_dropped_hop() {
        if !has_receipts("80c9") {
            return;
        }
        let r = load_receipts("80c9");
        let h =
            B256::from_str("0xca16e1d9948d89875f3c1108759cd5d0ba803f5d553959b102d76752d5a43aab")
                .unwrap();
        let t = truth(&r[&h], LEADER_80C9);
        let spy = address!("117cc2133c37b721f49de2a7a74833232b3b4c0c");
        let meme = t.token_received.unwrap();
        assert!(meme.as_slice().starts_with(&[0xe8, 0xf0, 0x34, 0xe2]));
        let good = Expect {
            token: meme,
            is_sell: false,
            v2: Default::default(),
            v3: t.v3_pools.clone(),
            v4_pool_ids: Default::default(),
            curves: 0,
        };
        check(&good, &t).unwrap();
        let wrong_token = Expect {
            token: spy,
            ..good.clone()
        };
        assert!(check(&wrong_token, &t).unwrap_err().contains("token"));
        let mut dropped = good.clone();
        dropped
            .v3
            .remove(&address!("ddcbba3666f578e3f09516f21ff85bfee859ab5e"));
        assert!(check(&dropped, &t).unwrap_err().contains("v3"));
    }

    /// "Live revert" names *our* mirror tx that reverted; the leader's own tx succeeded.
    /// The receipt proves the route the stub got wrong: two V3 hops then a Pons curve
    /// (`0xc3feb226…`, ERC20 quote `0xd5f3…`) delivering `0xadb00d…687a` — no V3 pool
    /// for the meme anywhere in the receipt.
    #[test]
    fn live_revert_leader_tx_succeeded_via_curve_not_v3() {
        if !has_receipts("2fd1") {
            return;
        }
        let r = load_receipts("2fd1");
        let h =
            B256::from_str("0xe2a4bcdfea05013345f528885f2da557f15bbac91d108e7980faa527af827a62")
                .unwrap();
        assert!(
            r[&h].status,
            "the leader's tx succeeded; only our copy reverted"
        );
        assert_eq!(r[&h].block, 57803392);
        let t = truth(&r[&h], LEADER_2FD1);
        assert_eq!(
            t.token_received,
            Some(address!("adb00d7314c909769c66f92e769bb997d44f687a"))
        );
        assert!(t
            .curves
            .contains(&address!("c3feb2261637159ffa653e304c6be7d5f0c1bf55")));
        assert_eq!(
            t.v3_pools,
            [
                address!("52e65b17fb6e5ba00ed806f37afcd2daa50271ca"),
                address!("d60a5d14db690b7afad71f76b108071d7175597d")
            ]
            .into_iter()
            .collect()
        );
    }

    /// Track A: the two 3a13 shapes that matter most, against their receipts.
    /// 0x322ccb03… is the leader tx behind our second live revert (x39 handoff §2):
    /// UR-inner → V4 on PoolManager with the meme hook; we fired a V3-200 pool for it.
    /// 0x29151de3… is a caf681 sell with the trailing unwrap hop the live decoder drops.
    #[test]
    fn x39_3a13_truths_v4_buy_and_caf_sell() {
        if !has_receipts("3a13") {
            return;
        }
        let r = load_receipts("3a13");
        let leader = address!("3a1345bc81e8479438234826f52e885f6817e4ef");
        let buy =
            B256::from_str("0x322ccb03f9042cfb7452caa486a114e72c178b1824ed87b8938f6f3c69f532cc")
                .unwrap();
        let t = truth(&r[&buy], leader);
        assert_eq!(t.sigma_tokens, None);
        assert_eq!(t.v4_swaps, 1);
        assert!(t
            .emitters
            .contains(&address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044")));
        assert_eq!(
            t.token_received,
            Some(address!("dee52f2ab639b6942b0d0f0565400b93b7a0fbe5"))
        );
        assert!(
            t.v3_pools.is_empty(),
            "we fired V3; the leader did V4: {:?}",
            t.v3_pools
        );

        let sell =
            B256::from_str("0x29151de3d0ae9524e56efaac1aa5aca31217644814b8cf47fc8dcaab60bdaab2")
                .unwrap();
        let t = truth(&r[&sell], leader);
        assert_eq!(
            t.token_spent,
            Some(address!("bb6fd0c0b84e85b64f4fdb0f80d55a91a28e2394"))
        );
        assert!(t
            .v3_pools
            .contains(&address!("55b076cbd4e75faf195450c918fff0c51532f90e")));
        assert_eq!(
            crate::create2::v3_pool_on(
                crate::create2::V3_FACTORY,
                address!("bb6fd0c0b84e85b64f4fdb0f80d55a91a28e2394"),
                crate::types::WETH,
                10_000
            ),
            address!("55b076cbd4e75faf195450c918fff0c51532f90e"),
            "caf681 fee-10000 pool is the CREATE2 pool the x39 decoder derives"
        );
        assert_eq!(t.v4_swaps, 0);
    }

    fn tape_rows(name: &str) -> Vec<crate::types::FeedTx> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("testdata")
            .join(name);
        let text = std::fs::read_to_string(path).unwrap();
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let v: serde_json::Value = serde_json::from_str(l).unwrap();
                crate::types::FeedTx {
                    tx_hash: v["tx_hash"].as_str().unwrap().parse().unwrap(),
                    from: v["from"].as_str().unwrap().parse().unwrap(),
                    to: v["to"].as_str().unwrap().parse().unwrap(),
                    value: alloy::primitives::U256::from_str(v["value"].as_str().unwrap()).unwrap(),
                    input: alloy::primitives::Bytes::from(
                        alloy::primitives::hex::decode(v["input"].as_str().unwrap()).unwrap(),
                    ),
                }
            })
            .collect()
    }

    /// The V4 PoolId we would swap on, recomputed for the 3a13 `0x322ccb03…` buy from
    /// the hop the x39 decoder emits (fee 0 / tick 200 / hooks `0xe5e7…`, token
    /// `0xdee52f2a…`), must be the receipt's `PoolManager.Swap` topic1. The decoder
    /// puts native (`address(0)`) on the ETH side and `_swapV4` keys on exactly that.
    #[test]
    fn v4_pool_id_of_3a13_322ccb03_is_the_receipt_swap_topic1() {
        if !has_receipts("3a13") || !crate::coverage::has_tape("leader_3a13_30d.jsonl") {
            return;
        }
        let r = load_receipts("3a13");
        let h =
            B256::from_str("0x322ccb03f9042cfb7452caa486a114e72c178b1824ed87b8938f6f3c69f532cc")
                .unwrap();
        let f = tape_rows("leader_3a13_30d.jsonl")
            .into_iter()
            .find(|f| f.tx_hash == h)
            .unwrap();
        let t = truth(&r[&h], f.from);
        assert_eq!(t.v4_pool_ids.len(), 1);
        let venues = crate::replay::default_venues();
        let venues = venues.as_slice();
        let idx = crate::index::WarmIndex::default();
        let v = crate::classify::classify(f.to, f.selector(), &idx, &venues).unwrap();
        let hops = v
            .decode_all(&f, &idx)
            .into_iter()
            .find_map(|d| match d {
                crate::types::Decoded::Exact(tr) => match tr.route {
                    crate::types::Route::Uniswap(hops) => Some(hops),
                    _ => None,
                },
                _ => None,
            })
            .unwrap();
        let v4: Vec<&Hop> = hops.iter().filter(|h| h.command_type == 2).collect();
        assert_eq!(v4.len(), 1);
        let hop = v4[0];
        assert_eq!(
            hop.token_in,
            Address::ZERO,
            "x39 emits native on the ETH side"
        );
        assert_eq!(
            hop.token_out,
            address!("dee52f2ab639b6942b0d0f0565400b93b7a0fbe5")
        );
        assert_eq!((hop.fee, hop.tick_spacing), (0, 200));
        assert_eq!(
            hop.hooks,
            address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044")
        );
        let id = v4_pool_id(hop);
        assert!(
            t.v4_pool_ids.contains(&id),
            "ours {id:#x} receipt {:?}",
            t.v4_pool_ids
        );
        // And the whole route passes `check`.
        let e = expect_from_hops(&hops, hop.token_out, false);
        check(&e, &t).unwrap();
        // Wrong hooks → different PoolId → `v4 pools:` error, not a silent pass.
        let mut wrong = hop.clone();
        wrong.hooks = Address::repeat_byte(0x11);
        let e = expect_from_hops(&[wrong], hop.token_out, false);
        let err = check(&e, &t).unwrap_err();
        assert!(err.starts_with("v4 pools:"), "{err}");
    }

    /// Offline vector for the negative-`tickSpacing` word. Derived with foundry:
    /// `cast abi-encode "f(address,address,uint24,int24,address)" … -- -1 …` refuses
    /// the negative int24, so the 160-byte `abi.encode` was built by hand — five
    /// 32-byte words: `0x…01`, `0x…02`, `0x…01f4` (500), `0xff…ff` (int24 -1
    /// sign-extended), `0x…03` — and hashed with `cast keccak`:
    /// `0x6578069e12ee1874e8a685f2097d4b3162add024392e984eba055823c52c4095`.
    /// The hop is built with `token_in > token_out` so the currency ordering is
    /// exercised as well.
    #[test]
    fn v4_pool_id_negative_tick_spacing_matches_cast_keccak() {
        let hop = Hop {
            command_type: 2,
            token_in: address!("0000000000000000000000000000000000000002"),
            token_out: address!("0000000000000000000000000000000000000001"),
            fee: 500,
            tick_spacing: -1,
            hooks: address!("0000000000000000000000000000000000000003"),
            payer: Address::ZERO,
            pool_manager: POOL_MANAGER,
            execute_in_phase2: true,
        };
        assert_eq!(
            v4_pool_id(&hop),
            b256!("6578069e12ee1874e8a685f2097d4b3162add024392e984eba055823c52c4095")
        );
    }

    /// Two distinct non-funding tokens delivered to the leader in one tx: the oracle
    /// must say so rather than trust the last `Transfer` (outermost-transfer rule).
    #[test]
    fn check_token_refuses_ambiguous_receipt() {
        let a = Address::repeat_byte(0xaa);
        let b = Address::repeat_byte(0xbb);
        let mut t = Truth::default();
        t.token_received = Some(b);
        t.received_tokens.extend([a, b]);
        let e = Expect {
            token: b,
            is_sell: false,
            v2: Default::default(),
            v3: Default::default(),
            v4_pool_ids: Default::default(),
            curves: 0,
        };
        let err = check_token(&e, &t).unwrap_err();
        assert!(err.starts_with("token: ambiguous"), "{err}");
        // Unambiguous receipt → the same expectation passes.
        t.received_tokens = [b].into_iter().collect();
        check_token(&e, &t).unwrap();
        // A sell only looks at what the leader spent.
        t.spent_tokens = [a].into_iter().collect();
        t.token_spent = Some(a);
        let sell = Expect {
            token: a,
            is_sell: true,
            ..e
        };
        check_token(&sell, &t).unwrap();
    }

    /// Every Sigma row: parse → expect_from_raw → check. Every other venue's Exact: check.
    /// Failed leader txs are skipped and counted. Rows without a receipt are counted
    /// (and, when they decode to a fireable Exact, printed — they escape the oracle).
    /// Sigma rows: parse → expect_from_raw → check_sigma (or token-only when
    /// `sigma_token_only`). Non-sigma Exacts use expect_from_hops → check.
    ///
    /// A row is `unfireable` when any hop kind is outside
    /// `encode::fireable_command_type` — `map_hop` would return `BadCommandType` and
    /// nothing would be fired — so only `check_token` runs for it. `exact` rows passed
    /// the full `check`; `pinned` rows are `ORACLE_KNOWN_FINDINGS` failing as recorded.
    /// `strict == false` skips the zero-failures assert (e90c UR multi-hop rows).
    fn sweep_with(tag: &str, tape: &str, strict: bool) -> (Counts, SweepFloors, Vec<String>) {
        use crate::types::{Decoded, Route};
        let receipts = load_receipts(tag);
        let venues = crate::replay::default_venues();
        let venues = venues.as_slice();
        let idx = crate::index::WarmIndex::default();
        let mut floors = SweepFloors::default();
        let mut c = Counts {
            sigma: 0,
            exact: 0,
            unfireable: 0,
            pinned: 0,
            failed_txs_skipped: 0,
            no_receipt: 0,
            no_receipt_fireable: 0,
        };
        let mut failures: Vec<String> = Vec::new();
        let known = |hash: B256| {
            ORACLE_KNOWN_FINDINGS
                .iter()
                .find(|(t, h, _)| *t == tag && B256::from_str(h).unwrap() == hash)
                .map(|(_, _, expected_contains)| *expected_contains)
        };
        let fireable_route = |hops: &[Hop]| {
            hops.iter()
                .all(|h| crate::encode::fireable_command_type(h.command_type))
        };
        for f in tape_rows(tape) {
            if f.selector() == crate::sigma::SIGMA_SEL {
                let Some(r) = receipts.get(&f.tx_hash) else {
                    c.no_receipt += 1;
                    continue;
                };
                let p = match sigma_grammar::parse(&f.input) {
                    Ok(p) => p,
                    Err(e) => {
                        failures.push(format!("{:#x} sigma parse {e:?}", f.tx_hash));
                        continue;
                    }
                };
                let e = expect_from_raw(&p);
                if !r.status {
                    c.failed_txs_skipped += 1;
                    continue;
                }
                let t = truth(r, f.from);
                let pin = known(f.tx_hash);
                // Pinned rows always get check_sigma so pool-set findings stay visible
                // even on Flap/Addr token-only routes.
                let res = if sigma_token_only(&p) && pin.is_none() {
                    check_token(&e, &t)
                } else {
                    check_sigma(&e, &t)
                };
                match (res, pin) {
                    (Ok(()), None) => c.sigma += 1,
                    (Err(msg), None) => {
                        failures.push(format!("{:#x} sigma {msg}", f.tx_hash))
                    }
                    (Err(msg), Some(expected)) if msg.contains(expected) => {
                        c.pinned += 1;
                        eprintln!(
                            "{tag} pinned finding (sigma): {:#x} {msg}",
                            f.tx_hash
                        );
                    }
                    (res, Some(expected)) => failures.push(format!(
                        "{:#x} sigma pinned finding changed — re-evaluate: expected message containing `{expected}`, got {res:?}",
                        f.tx_hash
                    )),
                }
                continue;
            }
            let venue = crate::classify::classify(f.to, f.selector(), &idx, &venues);
            let Some(r) = receipts.get(&f.tx_hash) else {
                c.no_receipt += 1;
                let escapes = venue.is_some_and(|v| {
                    v.decode_all(&f, &idx).iter().any(|d| match d {
                        Decoded::Exact(tr) => match &tr.route {
                            Route::Uniswap(hops) => fireable_route(hops),
                            _ => false,
                        },
                        _ => false,
                    })
                });
                if escapes {
                    c.no_receipt_fireable += 1;
                    eprintln!("{tag} no receipt for fireable Exact: {:#x}", f.tx_hash);
                }
                continue;
            };
            let Some(v) = venue else {
                continue;
            };
            let t = truth(r, f.from);
            for d in v.decode_all(&f, &idx) {
                let Decoded::Exact(tr) = d else { continue };
                let Route::Uniswap(hops) = &tr.route else {
                    continue; // Direct (Pons launch) routes are checked by pons.rs goldens
                };
                if !r.status {
                    c.failed_txs_skipped += 1;
                    continue;
                }
                let fireable = fireable_route(hops);
                let e = expect_from_hops(hops, tr.token, tr.is_sell);
                let pin = known(f.tx_hash);
                // Pinned rows always get the full check so the finding stays visible
                // even while another hop kind keeps the route unfireable.
                let res = if fireable || pin.is_some() {
                    check(&e, &t)
                } else {
                    check_token(&e, &t)
                };
                match (res, pin) {
                    (Ok(()), None) if !fireable => c.unfireable += 1,
                    (Ok(()), None) => {
                        c.exact += 1;
                        *floors
                            .exact_by_venue
                            .entry(venue_label(tr.venue).to_string())
                            .or_insert(0) += 1;
                        *floors
                            .exact_by_selector
                            .entry(sel_hex(f.selector()))
                            .or_insert(0) += 1;
                    }
                    (Err(msg), None) => {
                        failures.push(format!("{:#x} {:?} {msg}", f.tx_hash, tr.venue))
                    }
                    (Err(msg), Some(expected)) if msg.contains(expected) => {
                        c.pinned += 1;
                        let cts: Vec<u8> = hops.iter().map(|h| h.command_type).collect();
                        eprintln!(
                            "{tag} pinned finding ({}): {:#x} {:?} cts={cts:?} {msg}",
                            if fireable { "fireable today" } else { "unfireable today" },
                            f.tx_hash,
                            tr.venue
                        );
                    }
                    (res, Some(expected)) => failures.push(format!(
                        "{:#x} {:?} pinned finding changed — re-evaluate: expected message containing `{expected}`, got {res:?}",
                        f.tx_hash, tr.venue
                    )),
                }
            }
        }
        // Printed before the assert so the counts survive a failing sweep.
        eprintln!(
            "{tag} oracle: sigma={} exact={} unfireable={} pinned={} failed_txs_skipped={} no_receipt={} no_receipt_fireable={} failures={}",
            c.sigma,
            c.exact,
            c.unfireable,
            c.pinned,
            c.failed_txs_skipped,
            c.no_receipt,
            c.no_receipt_fireable,
            failures.len()
        );
        if strict {
            assert!(
                failures.is_empty(),
                "{tag}: {} oracle failures, first 20:\n{}",
                failures.len(),
                failures
                    .iter()
                    .take(20)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
        (c, floors, failures)
    }

    fn sweep(tag: &str, tape: &str) -> Counts {
        sweep_with(tag, tape, true).0
    }

    fn run_sweep(tag: &str, tape: &str) -> (Counts, Vec<String>) {
        let (c, _, failures) = sweep_with(tag, tape, false);
        (c, failures)
    }

    // Per-tape pins (observed on the committed 2026-09-08 tapes + receipts). Re-pin
    // only with a receipt-backed reason in the commit message.
    // 2778 Sigma rows all have receipts on 2fd1; no_receipt: 160 is non-Sigma.

    #[test]
    fn oracle_2fd1_every_sigma_row_and_every_exact() {
        if !has_receipts("2fd1") || !crate::coverage::has_tape("leader_2fd1_30d.jsonl") {
            return;
        }
        // `sigma` counts grammar-checked Unpinned limit rows, not fireable Exacts.
        assert_eq!(
            sweep("2fd1", "leader_2fd1_30d.jsonl"),
            Counts {
                sigma: 2821,
                exact: 45,
                unfireable: 2,
                pinned: 16,
                failed_txs_skipped: 0,
                no_receipt: 155,
                no_receipt_fireable: 0,
            }
        );
    }

    #[test]
    fn oracle_80c9_every_row() {
        if !has_receipts("80c9") {
            return;
        }
        let (c, floors, _) = sweep_with("80c9", "leader_80c9_sent.jsonl", true);
        assert_eq!(
            c,
            Counts {
                sigma: 10,
                // GMGN ct5 -> kind 1 (derived pool, not GMGN's payer) turns 23
                // previously-unfireable rows into checked Exact; zero receipt
                // failures among them (verified by this test's own assert_eq).
                exact: 750,
                unfireable: 7,
                pinned: 0,
                failed_txs_skipped: 0,
                no_receipt: 0,
                no_receipt_fireable: 0,
            }
        );
        assert_eq!(floors.exact_by_selector.get("0x549299b8").copied(), Some(4));
        assert_eq!(floors.exact_by_selector.get("0x3593564c").copied(), Some(3));
    }

    /// Track A gate. Every 3a13 Exact (UR-inner V4, caf681 V3, V2, C062 tick 200/2000)
    /// against its receipt; the V4 rows are checked by PoolId (currencies, fee, tick
    /// spacing, hooks), V3/V2 rows for the exact pool. 3a13 has no gmgn rows, so
    /// `unfireable == pinned == 0`; receipts were pulled for the whole tape (Task 7),
    /// so `no_receipt_fireable` must stay 0.
    #[test]
    fn oracle_3a13_every_exact() {
        if !has_receipts("3a13") || !crate::coverage::has_tape("leader_3a13_30d.jsonl") {
            return;
        }
        // Explicitly caps off: the 704 Pons routes are `CurveHopB1`, not Exact.
        crate::encode::with_caps(crate::encode::SwapperCaps::default(), || {
            assert_eq!(
                sweep("3a13", "leader_3a13_30d.jsonl"),
                Counts {
                    sigma: 0,
                    exact: 1274,
                    unfireable: 0,
                    pinned: 0,
                    failed_txs_skipped: 0,
                    no_receipt: 34,
                    no_receipt_fireable: 0,
                }
            );
        });
    }

    /// Track A, caps on: the 702 Pons routes x39 now emits as kind-3 hops are fireable,
    /// so they get the full `check` — token orientation (meme received on buys / spent
    /// on sells) and exactly one curve emitter (`Buy`/`Sell` topic) per route, plus the
    /// V3/V4 pools of the mixed USDG- and meme-quoted routes. Any failure here is a
    /// decoder bug (quote/meme orientation or a non-Pons inner mislabelled), never a
    /// reason to weaken `check`. `unfireable` stays 0: kind 3 is fireable under caps.
    #[test]
    fn oracle_3a13_every_exact_with_curve_caps() {
        if !has_receipts("3a13") || !crate::coverage::has_tape("leader_3a13_30d.jsonl") {
            return;
        }
        crate::encode::with_caps(
            crate::encode::SwapperCaps {
                pons_curve: true,
                resolve: false,
            },
            || {
                assert_eq!(
                    sweep("3a13", "leader_3a13_30d.jsonl"),
                    Counts {
                        sigma: 0,
                        exact: 1974,
                        unfireable: 0,
                        pinned: 0,
                        failed_txs_skipped: 0,
                        no_receipt: 34,
                        no_receipt_fireable: 0,
                    }
                );
            },
        );
    }

    /// e90c is UR-only on the refreshed tape. Multi-hop rows fail pool checks
    /// until later arms land, so this sweep is non-strict — but the observed
    /// Counts and failure count are pins (not `exact >= 1`).
    #[test]
    fn oracle_e90c_observed_counts() {
        if !has_receipts("e90c") || !crate::coverage::has_tape("leader_e90c_30d.jsonl") {
            return;
        }
        let (c, failures) = run_sweep("e90c", "leader_e90c_30d.jsonl");
        eprintln!(
            "e90c oracle: exact={} no_receipt={} failures={} (UR multi-hop gaps expected)",
            c.exact,
            c.no_receipt,
            failures.len()
        );
        assert_eq!(
            c,
            Counts {
                sigma: 0,
                exact: 1177,
                unfireable: 0,
                pinned: 0,
                failed_txs_skipped: 0,
                no_receipt: 38,
                no_receipt_fireable: 0,
            }
        );
        assert_eq!(
            failures.len(),
            5503,
            "new UR oracle class or a hop fix — re-pin"
        );
    }

    #[test]
    fn oracle_4d96_d20_547dd6_every_exact() {
        if !has_receipts("4d96") || !crate::coverage::has_tape("leader_4d96_30d.jsonl") {
            return;
        }
        for (tag, tape, want) in [
            (
                "4d96",
                "leader_4d96_30d.jsonl",
                Counts {
                    sigma: 0,
                    exact: 2501,
                    unfireable: 2736,
                    pinned: 5,
                    failed_txs_skipped: 0,
                    no_receipt: 62,
                    no_receipt_fireable: 0,
                },
            ),
            (
                "d20dd65",
                "leader_d20dd65_30d.jsonl",
                Counts {
                    sigma: 0,
                    exact: 2177,
                    unfireable: 1476,
                    pinned: 6,
                    failed_txs_skipped: 0,
                    no_receipt: 10,
                    no_receipt_fireable: 0,
                },
            ),
            (
                "547dd6",
                "leader_547dd6_30d.jsonl",
                Counts {
                    sigma: 0,
                    // +51 V2Router receipt-backed Exacts (58 more are no_receipt_fireable)
                    exact: 10519,
                    unfireable: 22,
                    pinned: 2,
                    failed_txs_skipped: 0,
                    no_receipt: 91,
                    no_receipt_fireable: 58,
                },
            ),
        ] {
            let (c, floors, _) = sweep_with(tag, tape, true);
            assert_eq!(c, want, "{tag}");
            if tag == "547dd6" {
                assert_eq!(
                    floors.exact_by_venue.get("v2_router").copied(),
                    Some(51),
                    "547dd6 V2Router receipt-backed exact"
                );
            }
        }
    }
}
