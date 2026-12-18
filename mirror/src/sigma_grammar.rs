//! Sigma `SigmaSwap(bytes)` (`0x08c1284c`) grammar. Pure calldata, no RPC, fail closed.
//!
//! Proven 2026-09-08 on 2788/2788 rows (2fd1 30d tape + 80c9): every blob parses
//! exactly to end-of-blob, every item carries its sequential index, every inline
//! V2/V3 pool CREATE2-matches a known factory. Anything the corpus did not show is
//! `Err(Reject)`, never a guess. Byte offsets below are inside the ABI `bytes` blob.
//!
//! header:
//!   n_addr u8 (1..=8); addr[n_addr] 20 B (addr[0] = token_in, addr[1] = token_out; zero = native)
//!   k u8; klist[k] u8 (indices of intermediate tokens; not needed for the route)
//!   00 01; amt_len u8; amount[amt_len] big-endian (== msg.value on buys, token wei on sells)
//!   00 00; fee_sink 20 B (`SIGMA_FEE_SINK`); 00 00 64
//!   referral u8: 00 | 01 addr20 u24
//!   00; n_items u8
//! items (n_items): index u8 (0-based, sequential) ; op u8 ; operands
//! ops (bytes after the op byte):
//!   00 i                                       wrap native → addr[i]
//!   0a i                                       approve addr[i]
//!   02 i o pair20 fee24 dest                   V2 swap (fee24 = 9970 for 0.3%)
//!   04 i o pool20 dest                         V3 swap
//!   05 i o fee24 tick24 hooks20 00 side dest c extra[2c]      V4 swap (PoolKey inline)
//!   09 …as 05… record14                        V4 swap + limit record (unpinned semantics)
//!   08 i o pool20 record14                     V3 swap + limit record (unpinned semantics)
//!   19 01 06 00 p i o a b                      Pons curve module (buy a,b = 1,5; sell 0,2)
//!   19 01 19 00 p i o target20 dest            address module (foreign curve)
//!   12 i o router20                            Flap router `0x26605f…`
//!   11 00 mode [x | target20 x]                pull addr[0] from sender (mode 1|2: 1 B; 3: 21 B)
//!   10 t0 t1 t2 t3 t4                          finish buy
//!   01 slot                                    finish sell
//!   0b 00 01 len count items…                  sub-program of `len` bytes, items indexed from 1
//! Sub-programs do not nest (never observed; rejected).

use crate::types::is_funding_asset;
use alloy::primitives::{address, Address, U256};

pub const SIGMA_SEL: [u8; 4] = [0x08, 0xc1, 0x28, 0x4c];
/// Sigma's fee sink; identical on every observed tx. Informational, not a decision input.
pub const SIGMA_FEE_SINK: Address = address!("b25750fa55b302c9a3997f64d24c0b14afdd3165");
/// Flap launchpad router reached via op 0x12. The swapper cannot execute it.
pub const FLAP_ROUTER: Address = address!("26605f322f7ff986f381bb9a6e3f5dab0beaeb09");
const MAX_ADDRS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    Envelope,
    Truncated { at: usize },
    Fixed { at: usize },
    AddrIndex { at: usize, idx: u8 },
    ItemIndex { at: usize, got: u8, want: u8 },
    UnknownOp { at: usize, op: u8 },
    SubProgram { at: usize },
    Leftover { at: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub addrs: Vec<Address>,
    pub intermediates: Vec<u8>,
    pub amount: U256,
    pub fee_sink: Address,
    pub referral: Option<(Address, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Wrap {
        to: u8,
    },
    Approve {
        token: u8,
    },
    V2 {
        i: u8,
        o: u8,
        pair: Address,
        fee_factor: u32,
        dest: u8,
    },
    V3 {
        i: u8,
        o: u8,
        pool: Address,
        dest: u8,
    },
    V4 {
        i: u8,
        o: u8,
        fee: u32,
        tick_spacing: i32,
        hooks: Address,
        side: u8,
        dest: u8,
        extra: Vec<u8>,
    },
    V3Limit {
        i: u8,
        o: u8,
        pool: Address,
        record: [u8; 14],
    },
    V4Limit {
        i: u8,
        o: u8,
        fee: u32,
        tick_spacing: i32,
        hooks: Address,
        side: u8,
        dest: u8,
        extra: Vec<u8>,
        record: [u8; 14],
    },
    Curve {
        param: u8,
        i: u8,
        o: u8,
        a: u8,
        b: u8,
    },
    AddrModule {
        param: u8,
        i: u8,
        o: u8,
        target: Address,
        dest: u8,
    },
    Flap {
        i: u8,
        o: u8,
        router: Address,
    },
    Pull {
        mode: u8,
        target: Option<Address>,
        flag: u8,
    },
    FinishBuy {
        tail: [u8; 5],
    },
    FinishSell {
        slot: u8,
    },
    Sub(Vec<Op>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub header: Header,
    pub ops: Vec<Op>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HopVenue {
    V2 {
        pair: Address,
        fee_factor: u32,
    },
    V3 {
        pool: Address,
    },
    V4 {
        fee: u32,
        tick_spacing: i32,
        hooks: Address,
    },
    Curve,
    Foreign(Address),
    Limit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawHop {
    pub token_in: Address,
    pub token_out: Address,
    pub venue: HopVenue,
}

struct Cur<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn u8(&mut self) -> Result<u8, Reject> {
        let v = *self.b.get(self.p).ok_or(Reject::Truncated { at: self.p })?;
        self.p += 1;
        Ok(v)
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], Reject> {
        let s = self
            .b
            .get(self.p..self.p + n)
            .ok_or(Reject::Truncated { at: self.p })?;
        self.p += n;
        Ok(s)
    }
    fn addr(&mut self) -> Result<Address, Reject> {
        Ok(Address::from_slice(self.take(20)?))
    }
    fn u24(&mut self) -> Result<u32, Reject> {
        let s = self.take(3)?;
        Ok(u32::from_be_bytes([0, s[0], s[1], s[2]]))
    }
    fn fixed(&mut self, want: &[u8]) -> Result<(), Reject> {
        let at = self.p;
        if self.take(want.len())? != want {
            return Err(Reject::Fixed { at });
        }
        Ok(())
    }
    fn idx(&mut self, n_addr: usize) -> Result<u8, Reject> {
        let at = self.p;
        let v = self.u8()?;
        if (v as usize) >= n_addr {
            return Err(Reject::AddrIndex { at, idx: v });
        }
        Ok(v)
    }
}

fn i24(v: u32) -> i32 {
    ((v << 8) as i32) >> 8
}

fn word_usize(w: &[u8]) -> Option<usize> {
    if w.len() != 32 || w[..28].iter().any(|b| *b != 0) {
        return None;
    }
    Some(u32::from_be_bytes([w[28], w[29], w[30], w[31]]) as usize)
}

/// The `bytes` payload of `SigmaSwap(bytes)`.
pub fn blob(input: &[u8]) -> Result<&[u8], Reject> {
    if input.len() < 4 + 64 || input[..4] != SIGMA_SEL {
        return Err(Reject::Envelope);
    }
    let off = word_usize(&input[4..36]).ok_or(Reject::Envelope)?;
    let start = 4usize.checked_add(off).ok_or(Reject::Envelope)?;
    let len_word = input.get(start..start + 32).ok_or(Reject::Envelope)?;
    let n = word_usize(len_word).ok_or(Reject::Envelope)?;
    let body = input
        .get(start + 32..start + 32 + n)
        .ok_or(Reject::Envelope)?;
    // ABI pads to a 32-byte boundary; anything past the padding is foreign.
    let padded_end = start + 32 + n.div_ceil(32) * 32;
    if input.len() > padded_end || input[start + 32 + n..].iter().any(|b| *b != 0) {
        return Err(Reject::Envelope);
    }
    Ok(body)
}

/// Packed 20-byte token table (`addr[0]` = in, `addr[1]` = out). Readable
/// even when the op tail is leftover / unknown, so PatchedCopy can name the
/// meme for `executeResolve` without a packed byte-slide.
pub fn header_addrs(input: &[u8]) -> Vec<Address> {
    let Ok(b) = blob(input) else {
        return Vec::new();
    };
    let mut c = Cur { b, p: 0 };
    let Ok(n_addr) = c.u8().map(|n| n as usize) else {
        return Vec::new();
    };
    if n_addr == 0 || n_addr > MAX_ADDRS {
        return Vec::new();
    }
    let mut addrs = Vec::with_capacity(n_addr);
    for _ in 0..n_addr {
        match c.addr() {
            Ok(a) => addrs.push(a),
            Err(_) => return Vec::new(),
        }
    }
    addrs
}

pub fn parse(input: &[u8]) -> Result<Program, Reject> {
    let b = blob(input)?;
    let mut c = Cur { b, p: 0 };
    let n_addr = c.u8()? as usize;
    if n_addr == 0 || n_addr > MAX_ADDRS {
        return Err(Reject::Fixed { at: 0 });
    }
    let mut addrs = Vec::with_capacity(n_addr);
    for _ in 0..n_addr {
        addrs.push(c.addr()?);
    }
    let k = c.u8()? as usize;
    let mut intermediates = Vec::with_capacity(k);
    for _ in 0..k {
        intermediates.push(c.idx(n_addr)?);
    }
    c.fixed(&[0x00, 0x01])?;
    let amt_len = c.u8()? as usize;
    if amt_len == 0 || amt_len > 32 {
        return Err(Reject::Fixed { at: c.p - 1 });
    }
    let amount = U256::from_be_slice(c.take(amt_len)?);
    c.fixed(&[0x00, 0x00])?;
    let fee_sink = c.addr()?;
    c.fixed(&[0x00, 0x00, 0x64])?;
    let referral = match c.u8()? {
        0x00 => None,
        0x01 => {
            let a = c.addr()?;
            let share = c.u24()?;
            Some((a, share))
        }
        _ => return Err(Reject::Fixed { at: c.p - 1 }),
    };
    c.fixed(&[0x00])?;
    let n_items = c.u8()? as usize;
    let mut ops = Vec::with_capacity(n_items);
    for k in 0..n_items {
        let at = c.p;
        let got = c.u8()?;
        let want = k as u8;
        if got != want {
            return Err(Reject::ItemIndex { at, got, want });
        }
        ops.push(op(&mut c, n_addr, 0)?);
    }
    if c.p != b.len() {
        return Err(Reject::Leftover { at: c.p });
    }
    Ok(Program {
        header: Header {
            addrs,
            intermediates,
            amount,
            fee_sink,
            referral,
        },
        ops,
    })
}

fn record14(c: &mut Cur) -> Result<[u8; 14], Reject> {
    let mut r = [0u8; 14];
    r.copy_from_slice(c.take(14)?);
    Ok(r)
}

fn op(c: &mut Cur, n_addr: usize, depth: u8) -> Result<Op, Reject> {
    let at = c.p;
    let code = c.u8()?;
    Ok(match code {
        0x00 => Op::Wrap { to: c.idx(n_addr)? },
        0x0a => Op::Approve {
            token: c.idx(n_addr)?,
        },
        0x02 => {
            let i = c.idx(n_addr)?;
            let o = c.idx(n_addr)?;
            let pair = c.addr()?;
            let fee_factor = c.u24()?;
            let dest = c.u8()?;
            Op::V2 {
                i,
                o,
                pair,
                fee_factor,
                dest,
            }
        }
        0x04 => {
            let i = c.idx(n_addr)?;
            let o = c.idx(n_addr)?;
            let pool = c.addr()?;
            let dest = c.u8()?;
            Op::V3 { i, o, pool, dest }
        }
        0x08 => {
            let i = c.idx(n_addr)?;
            let o = c.idx(n_addr)?;
            let pool = c.addr()?;
            let record = record14(c)?;
            Op::V3Limit { i, o, pool, record }
        }
        0x05 | 0x09 => {
            let i = c.idx(n_addr)?;
            let o = c.idx(n_addr)?;
            let fee = c.u24()?;
            let tick_spacing = i24(c.u24()?);
            let hooks = c.addr()?;
            c.fixed(&[0x00])?;
            let side = c.u8()?;
            let dest = c.u8()?;
            let n_extra = c.u8()? as usize;
            let extra = c.take(2 * n_extra)?.to_vec();
            if code == 0x05 {
                Op::V4 {
                    i,
                    o,
                    fee,
                    tick_spacing,
                    hooks,
                    side,
                    dest,
                    extra,
                }
            } else {
                let record = record14(c)?;
                Op::V4Limit {
                    i,
                    o,
                    fee,
                    tick_spacing,
                    hooks,
                    side,
                    dest,
                    extra,
                    record,
                }
            }
        }
        0x19 => {
            c.fixed(&[0x01])?;
            let module = c.u8()?;
            c.fixed(&[0x00])?;
            let param = c.u8()?;
            match module {
                0x06 => {
                    let i = c.idx(n_addr)?;
                    let o = c.idx(n_addr)?;
                    let a = c.u8()?;
                    let b = c.u8()?;
                    Op::Curve { param, i, o, a, b }
                }
                0x19 => {
                    let i = c.idx(n_addr)?;
                    let o = c.idx(n_addr)?;
                    let target = c.addr()?;
                    let dest = c.u8()?;
                    Op::AddrModule {
                        param,
                        i,
                        o,
                        target,
                        dest,
                    }
                }
                other => return Err(Reject::UnknownOp { at, op: other }),
            }
        }
        0x12 => {
            let i = c.idx(n_addr)?;
            let o = c.idx(n_addr)?;
            let router = c.addr()?;
            Op::Flap { i, o, router }
        }
        0x11 => {
            c.fixed(&[0x00])?;
            let mode = c.u8()?;
            match mode {
                1 | 2 => {
                    let flag = c.u8()?;
                    Op::Pull {
                        mode,
                        target: None,
                        flag,
                    }
                }
                3 => {
                    let target = c.addr()?;
                    let flag = c.u8()?;
                    Op::Pull {
                        mode,
                        target: Some(target),
                        flag,
                    }
                }
                _ => return Err(Reject::UnknownOp { at, op: code }),
            }
        }
        0x10 => {
            let mut tail = [0u8; 5];
            tail.copy_from_slice(c.take(5)?);
            Op::FinishBuy { tail }
        }
        0x01 => Op::FinishSell { slot: c.u8()? },
        0x0b => {
            if depth > 0 {
                return Err(Reject::SubProgram { at });
            }
            c.fixed(&[0x00, 0x01])?;
            let len = c.u8()? as usize;
            let body_at = c.p;
            let body = c.take(len)?;
            let mut s = Cur { b: body, p: 0 };
            let _count = s.u8()?; // not the item count; items are index-checked below
            let mut inner = Vec::new();
            let mut want = 1u8;
            while s.p < body.len() {
                let iat = body_at + s.p;
                let got = s.u8()?;
                if got != want {
                    return Err(Reject::ItemIndex { at: iat, got, want });
                }
                inner.push(op(&mut s, n_addr, depth + 1).map_err(|e| shift(e, body_at))?);
                want = want.checked_add(1).ok_or(Reject::SubProgram { at })?;
            }
            Op::Sub(inner)
        }
        other => return Err(Reject::UnknownOp { at, op: other }),
    })
}

/// Re-base a sub-program offset onto the blob so rejects are addressable.
fn shift(e: Reject, base: usize) -> Reject {
    match e {
        Reject::Truncated { at } => Reject::Truncated { at: at + base },
        Reject::Fixed { at } => Reject::Fixed { at: at + base },
        Reject::AddrIndex { at, idx } => Reject::AddrIndex { at: at + base, idx },
        Reject::ItemIndex { at, got, want } => Reject::ItemIndex {
            at: at + base,
            got,
            want,
        },
        Reject::UnknownOp { at, op } => Reject::UnknownOp { at: at + base, op },
        Reject::SubProgram { at } => Reject::SubProgram { at: at + base },
        e => e,
    }
}

fn push_hops(ops: &[Op], addrs: &[Address], out: &mut Vec<RawHop>) {
    for o in ops {
        let (i, o_, venue) = match o {
            Op::V2 {
                i,
                o,
                pair,
                fee_factor,
                ..
            } => (
                *i,
                *o,
                HopVenue::V2 {
                    pair: *pair,
                    fee_factor: *fee_factor,
                },
            ),
            Op::V3 { i, o, pool, .. } => (*i, *o, HopVenue::V3 { pool: *pool }),
            Op::V4 {
                i,
                o,
                fee,
                tick_spacing,
                hooks,
                ..
            } => (
                *i,
                *o,
                HopVenue::V4 {
                    fee: *fee,
                    tick_spacing: *tick_spacing,
                    hooks: *hooks,
                },
            ),
            Op::V3Limit { i, o, .. } | Op::V4Limit { i, o, .. } => (*i, *o, HopVenue::Limit),
            Op::Curve { i, o, .. } => (*i, *o, HopVenue::Curve),
            Op::AddrModule { i, o, target, .. } => (*i, *o, HopVenue::Foreign(*target)),
            Op::Flap { i, o, router } => (*i, *o, HopVenue::Foreign(*router)),
            Op::Sub(inner) => {
                push_hops(inner, addrs, out);
                continue;
            }
            Op::Wrap { .. }
            | Op::Approve { .. }
            | Op::Pull { .. }
            | Op::FinishBuy { .. }
            | Op::FinishSell { .. } => continue,
        };
        // indices were range-checked by the parser
        out.push(RawHop {
            token_in: addrs[i as usize],
            token_out: addrs[o_ as usize],
            venue,
        });
    }
}

/// Swap hops in execution order. Wrap/approve/pull/finish carry no route information.
pub fn raw_hops(p: &Program) -> Vec<RawHop> {
    let mut out = Vec::with_capacity(4);
    push_hops(&p.ops, &p.header.addrs, &mut out);
    out
}

/// Sigma puts the funding asset first on buys (native = zero address).
pub fn is_buy(p: &Program) -> bool {
    is_funding_asset(p.header.addrs[0])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::WETH;
    use alloy::primitives::address;

    fn fx(name: &str) -> Vec<u8> {
        let p =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("testdata/{name}.bin"));
        std::fs::read(p).unwrap_or_else(|_| panic!("{name}"))
    }

    #[test]
    fn live_revert_e2a4_is_v3_v3_curve_to_declared_meme() {
        let p = parse(&fx("sigma_live_revert_e2a4")).unwrap();
        assert_eq!(p.header.fee_sink, SIGMA_FEE_SINK);
        assert!(p.header.addrs[0].is_zero());
        assert_eq!(
            p.header.addrs[1],
            address!("adb00d7314c909769c66f92e769bb997d44f687a")
        );
        assert_eq!(p.header.amount, U256::from(100_000_000_000_000_000u128));
        let hops = raw_hops(&p);
        assert_eq!(hops.len(), 3);
        assert_eq!(hops[0].token_in, WETH);
        assert!(
            matches!(hops[0].venue, HopVenue::V3 { pool } if pool == address!("52e65b17fb6e5ba00ed806f37afcd2daa50271ca"))
        );
        assert!(
            matches!(hops[1].venue, HopVenue::V3 { pool } if pool == address!("d60a5d14db690b7afad71f76b108071d7175597d"))
        );
        assert_eq!(hops[2].venue, HopVenue::Curve);
        assert_eq!(hops[2].token_out, p.header.addrs[1]);
        assert!(is_buy(&p));
    }

    #[test]
    fn ca16_is_two_v3_hops_to_e8f0_not_spy() {
        let p = parse(&fx("sigma_ca16_two_v3")).unwrap();
        let hops = raw_hops(&p);
        assert_eq!(hops.len(), 2);
        assert!(
            matches!(hops[0].venue, HopVenue::V3 { pool } if pool == address!("ddcbba3666f578e3f09516f21ff85bfee859ab5e"))
        );
        assert_eq!(
            hops[0].token_out,
            address!("117cc2133c37b721f49de2a7a74833232b3b4c0c")
        ); // SPY intermediate
        assert!(matches!(hops[1].venue, HopVenue::V3 { .. }));
        assert_eq!(hops[1].token_out, p.header.addrs[1]);
        // Receipt-proven final token (the handoff wrongly called this a 1-hop SPY buy).
        assert!(
            hops[1]
                .token_out
                .as_slice()
                .starts_with(&[0xe8, 0xf0, 0x34, 0xe2]),
            "{}",
            hops[1].token_out
        );
    }

    #[test]
    fn curve_only_buy_and_sell() {
        let b = parse(&fx("sigma_curve_buy_db5f")).unwrap();
        assert_eq!(
            raw_hops(&b),
            vec![RawHop {
                token_in: Address::ZERO,
                token_out: b.header.addrs[1],
                venue: HopVenue::Curve
            }]
        );
        assert!(matches!(
            b.ops[0],
            Op::Curve {
                param: 0x1e,
                i: 0,
                o: 1,
                a: 1,
                b: 5
            }
        ));
        let s = parse(&fx("sigma_curve_sell_421e")).unwrap();
        assert!(!is_buy(&s));
        let h = raw_hops(&s);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].token_in, s.header.addrs[0]);
        assert!(h[0].token_out.is_zero());
        assert!(matches!(
            s.ops[0],
            Op::Pull {
                mode: 2,
                target: None,
                flag: 0
            }
        ));
    }

    #[test]
    fn v4_hook_buy_has_pool_key_and_sub_program() {
        let p = parse(&fx("sigma_v4_hook_buy_060e")).unwrap();
        assert!(matches!(p.ops[0], Op::Sub(_)));
        let h = raw_hops(&p);
        assert_eq!(h.len(), 1);
        match h[0].venue {
            HopVenue::V4 {
                fee,
                tick_spacing,
                hooks,
            } => {
                assert_eq!((fee, tick_spacing), (0, 200));
                assert_eq!(hooks, address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044"));
            }
            other => panic!("{other:?}"),
        }
        assert!(h[0].token_in.is_zero());
        assert_eq!(h[0].token_out, p.header.addrs[1]);
    }

    #[test]
    fn v4_sell_extra_pairs_are_consumed() {
        let p = parse(&fx("sigma_v4_sell_d2c9")).unwrap();
        let Op::Sub(inner) = &p.ops[0] else {
            panic!("sub")
        };
        assert!(
            matches!(&inner[0], Op::V4 { side: 1, dest: 2, extra, .. } if extra == &vec![0x01, 0x05])
        );
        assert!(matches!(inner[1], Op::Pull { mode: 1, .. }));
        assert_eq!(raw_hops(&p).len(), 1);
    }

    #[test]
    fn v2_buy_carries_pair_and_fee_factor() {
        let p = parse(&fx("sigma_v2_buy_db15")).unwrap();
        let h = raw_hops(&p);
        assert_eq!(h.len(), 1);
        assert!(matches!(
            h[0].venue,
            HopVenue::V2 {
                fee_factor: 9970,
                ..
            }
        ));
        assert_eq!(h[0].token_in, WETH);
    }

    #[test]
    fn flap_router_is_foreign() {
        let p = parse(&fx("sigma_flap_a200")).unwrap();
        let h = raw_hops(&p);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].venue, HopVenue::Foreign(FLAP_ROUTER));
    }

    #[test]
    fn v3_then_v4_in_sub_program_with_approve() {
        let p = parse(&fx("sigma_v3_v4_buy_c8c5")).unwrap();
        let Op::Sub(inner) = &p.ops[0] else {
            panic!("sub")
        };
        assert!(matches!(inner[0], Op::Wrap { to: 2 }));
        assert!(matches!(inner[1], Op::Approve { token: 3 }));
        assert!(matches!(
            inner[2],
            Op::V3 {
                i: 2,
                o: 3,
                dest: 1,
                ..
            }
        ));
        assert!(matches!(inner[3], Op::V4 { i: 3, o: 1, .. }));
        assert!(matches!(inner[4], Op::FinishBuy { .. }));
        assert_eq!(raw_hops(&p).len(), 2);
    }

    #[test]
    fn corpus_parses_to_eof_with_sequential_indices() {
        for tape in ["leader_2fd1_30d.jsonl", "leader_80c9_sent.jsonl"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("testdata")
                .join(tape);
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            let mut n = 0usize;
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let v: serde_json::Value = serde_json::from_str(line).unwrap();
                let input = alloy::primitives::hex::decode(v["input"].as_str().unwrap()).unwrap();
                if input.get(..4) != Some(&SIGMA_SEL[..]) {
                    continue;
                }
                n += 1;
                let p = parse(&input).unwrap_or_else(|e| panic!("{} {e:?}", v["tx_hash"]));
                assert!(!raw_hops(&p).is_empty(), "{} no hops", v["tx_hash"]);
            }
            let want = if tape.starts_with("leader_2fd1") {
                2837
            } else {
                10
            };
            assert_eq!(n, want, "{tape} sigma rows");
        }
    }

    #[test]
    fn smashed_bytes_are_rejected_not_guessed() {
        // db5f: input len 164 = 4 sel + 32 offset + 32 len + 91 blob + 5 zero pad.
        // Offsets are computed from the ABI length word, NOT from the end of the
        // input, because the blob is zero-padded to a 32-byte boundary.
        let good = fx("sigma_curve_buy_db5f");
        let start = 4 + 64;
        let blob_len = u32::from_be_bytes(good[4 + 60..4 + 64].try_into().unwrap()) as usize;
        assert_eq!(blob_len, 91);
        let end = start + blob_len;

        let mut bad_hdr = good.clone();
        bad_hdr[start + 1 + 40 + 1] = 0x07; // the fixed 0x00 before 0x01 after klist
        assert!(matches!(parse(&bad_hdr), Err(Reject::Fixed { .. })));

        let mut bad_op = good.clone();
        bad_op[end - 9] = 0x7f; // opcode byte (0x19) of the single item
        assert!(matches!(
            parse(&bad_op),
            Err(Reject::UnknownOp { op: 0x7f, .. })
        ));

        let mut leftover = good.clone();
        leftover[4 + 63] += 1; // length word 91 → 92: blob now swallows one pad byte → Leftover
        assert!(matches!(parse(&leftover), Err(Reject::Leftover { .. })));
        let addrs = header_addrs(&leftover);
        assert_eq!(addrs, parse(&good).unwrap().header.addrs);

        let mut idx = good.clone();
        idx[end - 4] = 0x09; // curve `i` index out of range (2 addrs)
        assert!(matches!(parse(&idx), Err(Reject::AddrIndex { idx: 9, .. })));
    }
}
