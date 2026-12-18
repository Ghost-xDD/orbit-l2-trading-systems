//! Off-path encoder for the simulation gate (spec §6.2). Reads a tape, decodes
//! with `default_venues()`, encodes every Exact buy with the real
//! `Venue::encode_buy`, prints calldata JSONL. No RPC, no keys, no signing.
//!
//! Mirrors the live path's warm-up: every venue `observe`s each tx before
//! `classify`, exactly as `detect_txs` does, so Pons curve buys (whose curve
//! address is only learnt from an earlier launch tx) classify on general tapes.
//!
//! `--size` is applied to every buy regardless of the leader's funding asset
//! (the calldata shape is unaffected; only `amountIn` differs).
//!
//! `--pons-curve` sets `MIRROR_SWAPPER_PONS_CURVE=1` in-process so the decoders emit
//! kind-3 (Pons curve) hops, exactly as the live binary does when the env var is set
//! on the box. Pair it with `--swapper <new contract>` so the calldata targets the
//! deployment that has `_swapCurve`. A kind-3 buy's `value` is still `0x0`: the
//! swapper pays the curve from its own native float, never from `msg.value`.

use alloy::primitives::{Address, U256};
use mirror::index::WarmIndex;
use mirror::replay::{default_venues, load_replay};
use mirror::types::{Decoded, EncodeCtx, FeedTx, Route};
use std::path::PathBuf;
use std::str::FromStr;

struct Args {
    tape: PathBuf,
    swapper: Address,
    recipient: Address,
    size: U256,
    leader: Option<Address>,
    limit: usize,
    sigma_only: bool,
    pons_curve: bool,
    selectors: Vec<[u8; 4]>,
}

fn parse_selector(s: &str) -> [u8; 4] {
    let s = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    assert!(
        s.len() == 8,
        "selector must be 4 bytes (8 hex chars), got {s:?}"
    );
    let mut out = [0u8; 4];
    alloy::primitives::hex::decode_to_slice(s, &mut out).expect("selector hex");
    out
}

fn parse_args() -> Args {
    let mut a = Args {
        tape: PathBuf::new(),
        swapper: Address::ZERO,
        recipient: Address::ZERO,
        size: U256::ZERO,
        leader: None,
        limit: usize::MAX,
        sigma_only: false,
        pons_curve: false,
        selectors: Vec::new(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        match k.as_str() {
            "--pons-curve" => a.pons_curve = true,
            "--tape" => a.tape = PathBuf::from(it.next().expect("--tape path")),
            "--swapper" => {
                a.swapper = Address::from_str(&it.next().expect("--swapper")).expect("swapper addr")
            }
            "--recipient" => {
                a.recipient =
                    Address::from_str(&it.next().expect("--recipient")).expect("recipient addr")
            }
            "--size" => a.size = U256::from_str(&it.next().expect("--size")).expect("size wei"),
            "--leader" => {
                a.leader =
                    Some(Address::from_str(&it.next().expect("--leader")).expect("leader addr"))
            }
            "--limit" => a.limit = it.next().expect("--limit").parse().expect("limit"),
            "--sigma-only" => a.sigma_only = true,
            "--selector" => {
                a.selectors
                    .push(parse_selector(&it.next().expect("--selector hex")));
            }
            other => panic!("unknown arg {other}"),
        }
    }
    assert!(
        a.tape.as_os_str().len() > 0,
        "need --tape <jsonl or dir of json>"
    );
    assert!(
        !a.swapper.is_zero() && !a.recipient.is_zero() && !a.size.is_zero(),
        "need --swapper --recipient --size"
    );
    a
}

fn main() {
    let a = parse_args();
    // Ordering matters: `swapper_caps()` is a OnceLock read from the environment on
    // its first call, and `parse_args` calls nothing that consults it. Set the flag
    // before `load_replay` / `default_venues` / any decode can trigger that first read.
    if a.pons_curve {
        std::env::set_var("MIRROR_SWAPPER_PONS_CURVE", "1");
    }
    eprintln!(
        "caps pons_curve={}",
        mirror::encode::swapper_caps().pons_curve
    );
    let txs = load_replay(&a.tape).expect("tape");
    let venues = default_venues();
    let venue_slice = venues.as_slice();
    let mut idx = WarmIndex::default();
    let ctx = EncodeCtx {
        swapper: a.swapper,
        recipient: a.recipient,
    };
    let mut n = 0usize;
    'txs: for tx in txs {
        if n >= a.limit {
            break 'txs;
        }
        if let Some(l) = a.leader {
            if tx.from != l {
                continue;
            }
        }
        let Some(to) = tx.to else { continue };
        let feed = FeedTx {
            tx_hash: tx.tx_hash,
            from: tx.from,
            to,
            value: tx.value,
            input: tx.input.clone(),
        };
        // Track B (Task 3): sigma_grammar::SIGMA_SEL
        if a.sigma_only && feed.selector() != mirror::sigma::SIGMA_SEL {
            continue;
        }
        if !a.selectors.is_empty() && !a.selectors.contains(&feed.selector()) {
            continue;
        }
        // Warm the index exactly like `detect_txs` (Pons curve -> token).
        for venue in venue_slice.iter() {
            venue.observe(&feed, &mut idx);
        }
        let Some(v) = mirror::classify::classify(feed.to, feed.selector(), &idx, &venue_slice)
        else {
            continue;
        };
        for d in v.decode_all(&feed, &idx) {
            if n >= a.limit {
                break 'txs;
            }
            let Decoded::Exact(t) = d else { continue };
            if t.is_sell {
                continue;
            }
            let (hops, hooks): (Vec<u8>, Vec<String>) = match &t.route {
                Route::Uniswap(h) => (
                    h.iter().map(|x| x.command_type).collect(),
                    h.iter()
                        .filter(|x| x.command_type == 2 && !x.hooks.is_zero())
                        .map(|x| format!("{:#x}", x.hooks))
                        .collect(),
                ),
                Route::Direct { .. } | Route::Passthrough { .. } => (vec![], vec![]),
            };
            let is_hooked = !hooks.is_empty();
            match v.encode_buy(&t, a.size, U256::from(1), &ctx) {
                Ok(call) => {
                    println!(
                        "{}",
                        serde_json::json!({
                            "tx_hash": format!("{:#x}", t.tx_hash),
                            "venue": format!("{:?}", t.venue),
                            "token": format!("{:#x}", t.token),
                            "hops": hops,
                            "is_hooked": is_hooked,
                            "hooks": hooks,
                            "to": format!("{:#x}", call.to),
                            "value": format!("{:#x}", call.value),
                            "calldata": format!("0x{}", alloy::primitives::hex::encode(&call.calldata)),
                        })
                    );
                    n += 1;
                }
                Err(e) => eprintln!("{:#x} {:?} not encodable: {e:?}", t.tx_hash, t.venue),
            }
        }
    }
    eprintln!("encoded {n} exact buys");
}
