//! Universal Router venue (spec 2026-09-05-mirror-n1-ur-decoder-design.md).
//! Calldata → legs → routes → one `LeaderTrade` per buy/sell. No RPC.

use crate::create2::{v2_pair, v3_pool};
use crate::encode::{encode_uniswap_buy, encode_uniswap_sell};
use crate::index::WarmIndex;
use crate::types::FeedTx;
use crate::types::{
    is_funding_asset, Call, Decoded, EncodeCtx, EncodeSkip, Hop, LeaderTrade, MinOutBasis,
    Position, Route, VenueId, POOL_MANAGER,
};
use crate::venue::Venue;
use alloy::primitives::{address, Address, Bytes, U256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};

pub const UR_ROUTER: Address = address!("8876789976decbfcbbbe364623c63652db8c0904");
pub const UR_ROUTER_2: Address = address!("53bf6b0684ec7ef91e1387da3d1a1769bc5a6f77");
pub const UR_ROUTER_3: Address = address!("204faca1764b154221e35c0d20abb3c525710498");
/// `execute(bytes,bytes[],uint256)`.
pub const UR_EXECUTE: [u8; 4] = [0x35, 0x93, 0x56, 0x4c];
/// `execute(bytes,bytes[])`. Same command list, no deadline word.
pub const UR_EXECUTE_NO_DEADLINE: [u8; 4] = [0x24, 0x85, 0x6b, 0xc3];

fn is_ur_router(to: Address) -> bool {
    to == UR_ROUTER || to == UR_ROUTER_2 || to == UR_ROUTER_3
}

fn is_ur_execute(selector: [u8; 4]) -> bool {
    selector == UR_EXECUTE || selector == UR_EXECUTE_NO_DEADLINE
}

/// Outer ABI only. Both overloads hand the same `(commands, inputs)` to `legs_of`.
fn commands_of(input: &[u8]) -> Option<(Bytes, Vec<Bytes>)> {
    let sel: [u8; 4] = input.get(..4)?.try_into().ok()?;
    if sel == UR_EXECUTE {
        let call = executeCall::abi_decode(input, false).ok()?;
        Some((call.commands, call.inputs))
    } else if sel == UR_EXECUTE_NO_DEADLINE {
        <(Bytes, Vec<Bytes>)>::abi_decode_params(input.get(4..)?, false).ok()
    } else {
        None
    }
}

const CMD_V3_IN: u8 = 0x00;
const CMD_V3_OUT: u8 = 0x01;
const CMD_SWEEP: u8 = 0x04;
const CMD_V2_IN: u8 = 0x08;
const CMD_V2_OUT: u8 = 0x09;
const CMD_PERMIT2_PERMIT: u8 = 0x0a;
const CMD_WRAP: u8 = 0x0b;
const CMD_UNWRAP: u8 = 0x0c;
const CMD_V4_SWAP: u8 = 0x10;
const ACT_SWAP_EXACT_IN_SINGLE: u8 = 0x06;
const ACT_SWAP_EXACT_IN: u8 = 0x07;
const ACT_SWAP_EXACT_OUT: u8 = 0x09;
const ACT_SETTLE: u8 = 0x0b;
const ACT_SETTLE_ALL: u8 = 0x0c;
const ACT_TAKE: u8 = 0x0e;
const ACT_TAKE_ALL: u8 = 0x0f;

/// UR `Constants.ADDRESS_THIS`: output stays in the router.
const ADDRESS_THIS: Address = address!("0000000000000000000000000000000000000002");

sol! {
    function execute(bytes commands, bytes[] inputs, uint256 deadline) external payable;

    struct PathKey {
        address intermediateCurrency;
        uint24 fee;
        int24 tickSpacing;
        address hooks;
        bytes hookData;
    }
    /// Five-word head as deployed on this chain (spec §1.3); `trailer` is always empty.
    struct ExactInputParams {
        address currencyIn;
        PathKey[] path;
        bytes trailer;
        uint128 amountIn;
        uint128 amountOutMinimum;
    }
    struct ExactOutputParams {
        address currencyOut;
        PathKey[] path;
        bytes trailer;
        uint128 amountOut;
        uint128 amountInMaximum;
    }
    struct PoolKey {
        address currency0;
        address currency1;
        uint24 fee;
        int24 tickSpacing;
        address hooks;
    }
    struct ExactInputSingleParams {
        PoolKey poolKey;
        bool zeroForOne;
        uint128 amountIn;
        uint128 amountOutMinimum;
        bytes hookData;
    }
    /// 547dd6 leftover V4 singles: same as above plus `sqrtPriceLimitX96`.
    struct ExactInputSingleParamsLimit {
        PoolKey poolKey;
        bool zeroForOne;
        uint128 amountIn;
        uint128 amountOutMinimum;
        uint160 sqrtPriceLimitX96;
        bytes hookData;
    }
}

fn is_contract_balance(a: U256) -> bool {
    a.bit(255)
}

/// One swap command, before routes are joined.
#[derive(Debug, Clone)]
pub struct Leg {
    pub hops: Vec<Hop>,
    /// `None`: spends whatever the router holds (`CONTRACT_BALANCE` / `OPEN_DELTA`).
    pub amount_in: Option<U256>,
    pub amount_out_min: U256,
    pub to_router: bool,
    pub exact_out: bool,
    pub hooked: bool,
}

#[derive(Debug, Default)]
pub struct UrDecode {
    pub trades: Vec<LeaderTrade>,
    pub unknown_cmd: usize,
    pub meme_to_meme: usize,
}

fn v3_hop(token_in: Address, token_out: Address, fee: u32) -> Hop {
    Hop {
        command_type: 1,
        token_in,
        token_out,
        fee,
        tick_spacing: 0,
        hooks: Address::ZERO,
        payer: v3_pool(token_in, token_out, fee),
        pool_manager: Address::ZERO,
        execute_in_phase2: true,
    }
}

fn v2_hop(token_in: Address, token_out: Address) -> Hop {
    Hop {
        command_type: 0,
        token_in,
        token_out,
        fee: 0,
        tick_spacing: 0,
        hooks: Address::ZERO,
        payer: v2_pair(token_in, token_out),
        pool_manager: Address::ZERO,
        execute_in_phase2: true,
    }
}

fn v4_hop(
    token_in: Address,
    token_out: Address,
    fee: u32,
    tick_spacing: i32,
    hooks: Address,
) -> Hop {
    Hop {
        command_type: 2,
        token_in,
        token_out,
        fee,
        tick_spacing,
        hooks,
        payer: Address::ZERO,
        pool_manager: POOL_MANAGER,
        execute_in_phase2: true,
    }
}

/// Packed V3 path `token(20) fee(3) token(20) [fee(3) token(20)]*` → `(in, out, fee)` per hop.
fn v3_path(path: &[u8]) -> Option<Vec<(Address, Address, u32)>> {
    if path.len() < 43 || (path.len() - 20) % 23 != 0 {
        return None;
    }
    let mut hops = Vec::with_capacity((path.len() - 20) / 23);
    let mut token_in = Address::from_slice(&path[..20]);
    let mut i = 20;
    while i + 23 <= path.len() {
        let fee = u32::from_be_bytes([0, path[i], path[i + 1], path[i + 2]]);
        let token_out = Address::from_slice(&path[i + 3..i + 23]);
        hops.push((token_in, token_out, fee));
        token_in = token_out;
        i += 23;
    }
    Some(hops)
}

fn v3_leg(input: &[u8], exact_out: bool) -> Option<Leg> {
    // (recipient, amountIn|amountOut, amountOutMin|amountInMax, bytes path, payerIsUser)
    let (recipient, a, b, path, _payer_is_user) =
        <(Address, U256, U256, Bytes, bool)>::abi_decode_params(input, false).ok()?;
    let mut pairs = v3_path(&path)?;
    let (amount_in, amount_out_min) = if exact_out {
        // exact-out paths are encoded output-first
        pairs.reverse();
        for p in pairs.iter_mut() {
            *p = (p.1, p.0, p.2);
        }
        (Some(b), a)
    } else if is_contract_balance(a) {
        (None, b)
    } else {
        (Some(a), b)
    };
    Some(Leg {
        hops: pairs.into_iter().map(|(i, o, f)| v3_hop(i, o, f)).collect(),
        amount_in,
        amount_out_min,
        to_router: recipient == ADDRESS_THIS,
        exact_out,
        hooked: false,
    })
}

fn v2_leg(input: &[u8], exact_out: bool) -> Option<Leg> {
    // (recipient, amountIn|amountOut, amountOutMin|amountInMax, address[] path, payerIsUser)
    let (recipient, a, b, path, _payer_is_user) =
        <(Address, U256, U256, Vec<Address>, bool)>::abi_decode_params(input, false).ok()?;
    if path.len() < 2 {
        return None;
    }
    let (amount_in, amount_out_min) = if exact_out {
        (Some(b), a)
    } else if is_contract_balance(a) {
        (None, b)
    } else {
        (Some(a), b)
    };
    Some(Leg {
        hops: path.windows(2).map(|w| v2_hop(w[0], w[1])).collect(),
        amount_in,
        amount_out_min,
        to_router: recipient == ADDRESS_THIS,
        exact_out,
        hooked: false,
    })
}

fn key_hop(token_in: Address, token_out: Address, k: &PathKey) -> Hop {
    v4_hop(
        token_in,
        token_out,
        k.fee.to::<u32>(),
        k.tickSpacing.as_i32(),
        k.hooks,
    )
}

struct V4Single {
    currency0: Address,
    currency1: Address,
    fee: u32,
    tick_spacing: i32,
    hooks: Address,
    zero_for_one: bool,
    amount_in: u128,
    amount_out_min: u128,
}

fn decode_v4_single(p: &[u8]) -> Option<V4Single> {
    if let Ok(x) = ExactInputSingleParams::abi_decode(p, false) {
        return Some(V4Single {
            currency0: x.poolKey.currency0,
            currency1: x.poolKey.currency1,
            fee: x.poolKey.fee.to::<u32>(),
            tick_spacing: x.poolKey.tickSpacing.as_i32(),
            hooks: x.poolKey.hooks,
            zero_for_one: x.zeroForOne,
            amount_in: x.amountIn,
            amount_out_min: x.amountOutMinimum,
        });
    }
    if let Ok(x) = ExactInputSingleParamsLimit::abi_decode(p, false) {
        return Some(V4Single {
            currency0: x.poolKey.currency0,
            currency1: x.poolKey.currency1,
            fee: x.poolKey.fee.to::<u32>(),
            tick_spacing: x.poolKey.tickSpacing.as_i32(),
            hooks: x.poolKey.hooks,
            zero_for_one: x.zeroForOne,
            amount_in: x.amountIn,
            amount_out_min: x.amountOutMinimum,
        });
    }
    None
}

fn peek_settle(actions: &[u8], params: &[Bytes], from: usize) -> Option<(U256, bool)> {
    for (a, p) in actions.iter().zip(params.iter()).skip(from) {
        if *a == ACT_SETTLE {
            if let Ok((_, amount, payer_is_user)) =
                <(Address, U256, bool)>::abi_decode_params(p, false)
            {
                return Some((amount, payer_is_user));
            }
        }
    }
    None
}

/// `V4_SWAP(bytes actions, bytes[] params)`. Only the two swap actions make
/// legs; `SETTLE` sizes an `OPEN_DELTA` swap, `TAKE(ADDRESS_THIS)` marks the
/// output as router-held. Everything else is ignored.
fn v4_legs(input: &[u8], out: &mut Vec<Leg>, unknown: &mut usize) {
    let Ok((actions, params)) = <(Bytes, Vec<Bytes>)>::abi_decode_params(input, false) else {
        *unknown += 1;
        return;
    };
    if actions.len() != params.len() {
        *unknown += 1;
        return;
    }
    let to_router = actions.iter().zip(params.iter()).any(|(a, p)| {
        *a == ACT_TAKE
            && <(Address, Address, U256)>::abi_decode_params(p, false)
                .is_ok_and(|(_, recipient, _)| recipient == ADDRESS_THIS)
    });
    // (amount, payerIsUser) of the most recent SETTLE before the current action.
    // 547dd6 leftover V4s put SETTLE *after* SWAP EXACT_IN_SINGLE; peek forward.
    let mut last_settle: Option<(U256, bool)> = None;
    for (i, (a, p)) in actions.iter().zip(params.iter()).enumerate() {
        match *a {
            ACT_SETTLE => {
                if let Ok((_, amount, payer_is_user)) =
                    <(Address, U256, bool)>::abi_decode_params(p, false)
                {
                    last_settle = Some((amount, payer_is_user));
                }
            }
            ACT_SWAP_EXACT_IN_SINGLE => {
                let Some(x) = decode_v4_single(p) else {
                    *unknown += 1;
                    continue;
                };
                let (token_in, token_out) = if x.zero_for_one {
                    (x.currency0, x.currency1)
                } else {
                    (x.currency1, x.currency0)
                };
                let hops = vec![v4_hop(token_in, token_out, x.fee, x.tick_spacing, x.hooks)];
                let amount_in = U256::from(x.amount_in);
                let amount_in = if amount_in.is_zero() {
                    match last_settle
                        .take()
                        .or_else(|| peek_settle(&actions, &params, i + 1))
                    {
                        None => {
                            *unknown += 1;
                            continue;
                        }
                        Some((amt, _)) if is_contract_balance(amt) => None,
                        Some((_, false)) => None,
                        Some((amt, true)) => Some(amt),
                    }
                } else {
                    Some(amount_in)
                };
                let hooked = hops.iter().any(|h| !h.hooks.is_zero());
                out.push(Leg {
                    hops,
                    amount_in,
                    amount_out_min: U256::from(x.amount_out_min),
                    to_router,
                    exact_out: false,
                    hooked,
                });
            }
            ACT_SWAP_EXACT_IN => {
                let Ok(x) = ExactInputParams::abi_decode(p, false) else {
                    *unknown += 1;
                    continue;
                };
                let mut hops = Vec::with_capacity(x.path.len());
                let mut token_in = x.currencyIn;
                for k in &x.path {
                    hops.push(key_hop(token_in, k.intermediateCurrency, k));
                    token_in = k.intermediateCurrency;
                }
                if hops.is_empty() {
                    *unknown += 1;
                    continue;
                }
                let amount_in = U256::from(x.amountIn);
                let amount_in = if amount_in.is_zero() {
                    // OPEN_DELTA: the size is what the last SETTLE paid in (spec §1.3).
                    // `take` so a later OPEN_DELTA cannot reuse the same SETTLE.
                    match last_settle
                        .take()
                        .or_else(|| peek_settle(&actions, &params, i + 1))
                    {
                        None => {
                            *unknown += 1;
                            continue;
                        }
                        Some((amt, _)) if is_contract_balance(amt) => None,
                        Some((_, false)) => None,
                        Some((amt, true)) => Some(amt),
                    }
                } else {
                    Some(amount_in)
                };
                let hooked = hops.iter().any(|h| !h.hooks.is_zero());
                out.push(Leg {
                    hops,
                    amount_in,
                    amount_out_min: U256::from(x.amountOutMinimum),
                    to_router,
                    exact_out: false,
                    hooked,
                });
            }
            ACT_SWAP_EXACT_OUT => {
                let Ok(x) = ExactOutputParams::abi_decode(p, false) else {
                    *unknown += 1;
                    continue;
                };
                // keys are input-first: key[0].currency is currencyIn, key[j] describes
                // the pool token[j] → token[j+1], the last pool ends at currencyOut
                let mut tokens: Vec<Address> =
                    x.path.iter().map(|k| k.intermediateCurrency).collect();
                tokens.push(x.currencyOut);
                let hops: Vec<Hop> = x
                    .path
                    .iter()
                    .enumerate()
                    .map(|(j, k)| key_hop(tokens[j], tokens[j + 1], k))
                    .collect();
                if hops.is_empty() {
                    *unknown += 1;
                    continue;
                }
                let hooked = hops.iter().any(|h| !h.hooks.is_zero());
                out.push(Leg {
                    hops,
                    amount_in: Some(U256::from(x.amountInMaximum)),
                    amount_out_min: U256::from(x.amountOut),
                    to_router,
                    exact_out: true,
                    hooked,
                });
            }
            ACT_SETTLE_ALL | ACT_TAKE_ALL => {}
            _ => {}
        }
    }
}

/// Commands → legs in calldata order. `unknown` counts commands we do not model.
fn legs_of(commands: &[u8], inputs: &[Bytes]) -> (Vec<Leg>, usize) {
    let mut legs = Vec::new();
    let mut unknown = 0usize;
    let mut wrap_amt: Option<U256> = None;
    for (i, cmd) in commands.iter().enumerate() {
        let Some(input) = inputs.get(i) else {
            unknown += 1;
            continue;
        };
        match cmd & 0x3f {
            CMD_V3_IN => match v3_leg(input, false) {
                Some(l) => legs.push(l),
                None => unknown += 1,
            },
            CMD_V3_OUT => match v3_leg(input, true) {
                Some(l) => legs.push(l),
                None => unknown += 1,
            },
            CMD_V2_IN => match v2_leg(input, false) {
                Some(l) => legs.push(l),
                None => unknown += 1,
            },
            CMD_V2_OUT => match v2_leg(input, true) {
                Some(l) => legs.push(l),
                None => unknown += 1,
            },
            CMD_V4_SWAP => v4_legs(input, &mut legs, &mut unknown),
            CMD_WRAP => {
                if let Ok((_, amount)) = <(Address, U256)>::abi_decode_params(input, false) {
                    if !amount.is_zero() {
                        wrap_amt = Some(amount);
                    }
                }
            }
            CMD_UNWRAP | CMD_SWEEP | CMD_PERMIT2_PERMIT => {}
            _ => unknown += 1,
        }
    }
    if let Some(amount) = wrap_amt {
        if let Some(first) = legs.first_mut() {
            if first.amount_in.is_none() && is_funding_asset(first_in(first)) {
                first.amount_in = Some(amount);
            }
        }
    }
    (legs, unknown)
}

fn first_in(l: &Leg) -> Address {
    l.hops.first().map(|h| h.token_in).unwrap_or(Address::ZERO)
}

fn last_out(l: &Leg) -> Address {
    l.hops.last().map(|h| h.token_out).unwrap_or(Address::ZERO)
}

/// Spec §1.4: a leg spending the router balance joins the most recent leg
/// that left that token in the router. Unmatched consumers are router dust.
fn routes_of(legs: Vec<Leg>) -> Vec<Leg> {
    let mut done: Vec<Leg> = Vec::new();
    let mut pending: Vec<Leg> = Vec::new();
    for leg in legs {
        let leg = if leg.amount_in.is_none() {
            let src_idx = pending.iter().rposition(|p| last_out(p) == first_in(&leg));
            let Some(src_idx) = src_idx else {
                continue;
            };
            let src = pending.remove(src_idx);
            let mut hops = src.hops;
            hops.extend(leg.hops);
            Leg {
                hops,
                amount_in: src.amount_in,
                amount_out_min: leg.amount_out_min,
                to_router: leg.to_router,
                exact_out: src.exact_out || leg.exact_out,
                hooked: src.hooked || leg.hooked,
            }
        } else {
            leg
        };
        if leg.to_router {
            pending.push(leg);
        } else {
            done.push(leg);
        }
    }
    done.extend(pending);
    done
}

/// Spec §1.5: funding → meme is a buy, meme → funding is a sell, else nothing.
fn trade_of(tx: &FeedTx, route: Leg, meme_to_meme: &mut usize) -> Option<LeaderTrade> {
    let first = first_in(&route);
    let last = last_out(&route);
    let (is_sell, token) = match (is_funding_asset(first), is_funding_asset(last)) {
        (true, false) => (false, last),
        (false, true) => (true, first),
        (true, true) => return None,
        (false, false) => {
            *meme_to_meme += 1;
            return None;
        }
    };
    let amount_in = route.amount_in?;
    Some(LeaderTrade {
        tx_hash: tx.tx_hash,
        leader: tx.from,
        venue: VenueId::Ur,
        token,
        amount_in,
        amount_out_min: route.amount_out_min,
        min_out_basis: if route.amount_out_min.is_zero() {
            MinOutBasis::AbsoluteFloor
        } else {
            MinOutBasis::Implied
        },
        route: Route::Uniswap(route.hops),
        is_sell,
        unknown_cmd: 0,
    })
}

/// `None` when the tx is not a UR `execute` or the outer ABI does not parse.
pub fn decode_ur(tx: &FeedTx) -> Option<UrDecode> {
    if !is_ur_router(tx.to) || !is_ur_execute(tx.selector()) {
        return None;
    }
    // Real UR calldata is ABI-valid but not always canonically re-encoded;
    // alloy 0.3 `validate=true` then returns ReserMismatch.
    let (commands, inputs) = commands_of(&tx.input)?;
    let (legs, unknown_cmd) = legs_of(&commands, &inputs);
    let mut out = UrDecode {
        unknown_cmd,
        ..Default::default()
    };
    for route in routes_of(legs) {
        if let Some(t) = trade_of(tx, route, &mut out.meme_to_meme) {
            out.trades.push(t);
        }
    }
    Some(out)
}

pub struct UrVenue;

impl Venue for UrVenue {
    fn id(&self) -> VenueId {
        VenueId::Ur
    }

    fn claims(&self, to: Address, selector: [u8; 4], _idx: &WarmIndex) -> bool {
        is_ur_router(to) && is_ur_execute(selector)
    }

    fn unadapted(&self, tx: &FeedTx) -> Option<crate::types::UnadaptedReason> {
        use crate::types::UnadaptedReason;
        if !self.claims(tx.to, tx.selector(), &WarmIndex::default()) {
            return None;
        }
        match decode_ur(tx) {
            None => Some(UnadaptedReason::UnknownOp),
            Some(d) if d.trades.is_empty() => Some(UnadaptedReason::TokenMismatch),
            Some(_) => None,
        }
    }

    /// First trade of the tx. Fixtures and guards use this; `detect_txs` uses `decode_all`.
    fn decode(&self, tx: &FeedTx, idx: &WarmIndex) -> Decoded {
        self.decode_all(tx, idx)
            .into_iter()
            .next()
            .unwrap_or(Decoded::None)
    }

    fn decode_all(&self, tx: &FeedTx, idx: &WarmIndex) -> Vec<Decoded> {
        if !self.claims(tx.to, tx.selector(), idx) {
            return vec![Decoded::None];
        }
        match decode_ur(tx) {
            Some(mut d) if !d.trades.is_empty() => {
                if let Some(first) = d.trades.first_mut() {
                    first.unknown_cmd = d.unknown_cmd as u32;
                }
                d.trades.into_iter().map(Decoded::Exact).collect()
            }
            _ => vec![Decoded::None],
        }
    }

    fn observe(&self, _tx: &FeedTx, _idx: &mut WarmIndex) {}

    fn encode_buy(
        &self,
        t: &LeaderTrade,
        size: U256,
        min_out: U256,
        ctx: &EncodeCtx,
    ) -> Result<Call, EncodeSkip> {
        encode_uniswap_buy(t, size, min_out, ctx)
    }

    fn encode_sell(
        &self,
        p: &Position,
        amount: U256,
        min_out: U256,
        ctx: &EncodeCtx,
    ) -> Result<Call, EncodeSkip> {
        encode_uniswap_sell(p, amount, min_out, ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ExitMode, FeedTx, WETH};
    use alloy::primitives::{address, Bytes, B256, U256};
    use std::path::Path;

    pub(super) const LEADER: Address = address!("e90c0a6c84125e82b1f8f5f3167953e73338f964");

    pub(super) fn tx(bin: &[u8], value: u128) -> FeedTx {
        FeedTx {
            tx_hash: B256::repeat_byte(0x11),
            from: LEADER,
            to: UR_ROUTER,
            value: U256::from(value),
            input: Bytes::copy_from_slice(bin),
        }
    }

    #[test]
    fn wrap_v3_buy_is_one_trade_with_create2_pool() {
        let d = decode_ur(&tx(
            include_bytes!("../testdata/ur_wrap_v3_buy.bin"),
            500_000_000_000_000_000,
        ))
        .expect("claims");
        assert_eq!(d.unknown_cmd, 0);
        assert_eq!(d.trades.len(), 1);
        let t = &d.trades[0];
        assert!(!t.is_sell);
        assert_eq!(t.venue, VenueId::Ur);
        assert_eq!(t.leader, LEADER);
        assert_eq!(
            t.token,
            address!("51fb76be80ab6daaa345d818f4e06441816b4fea")
        );
        assert_eq!(t.amount_in, U256::from(500_000_000_000_000_000u128));
        assert_eq!(
            t.amount_out_min,
            U256::from_str_radix("1249856581614064650424114", 10).unwrap()
        );
        assert_eq!(t.min_out_basis, MinOutBasis::Implied);
        let Route::Uniswap(hops) = &t.route else {
            panic!("uniswap")
        };
        assert_eq!(hops.len(), 1);
        assert_eq!(hops[0].command_type, 1);
        assert_eq!(hops[0].token_in, WETH);
        assert_eq!(hops[0].token_out, t.token);
        assert_eq!(hops[0].fee, 10_000);
        assert_eq!(
            hops[0].payer,
            address!("dB1b57704d5122058FF925C1E765c17B21D065EC"),
            "V3 pool via CREATE2"
        );
        assert!(hops[0].execute_in_phase2);
    }

    #[test]
    fn v4_open_delta_settle_after_swap_is_exact() {
        let d = decode_ur(&tx(
            include_bytes!("../testdata/ur_547dd6_v4_open_delta.bin"),
            160_000_000_000_000_000,
        ))
        .expect("claims");
        assert!(
            !d.trades.is_empty(),
            "V4 ExactInputSingle with sqrtPriceLimit must still decode"
        );
        assert_eq!(d.unknown_cmd, 0);
        let t = &d.trades[0];
        assert_eq!(t.venue, VenueId::Ur);
        assert_eq!(t.amount_in, U256::from(160_000_000_000_000_000u128));
        assert!(!t.is_sell);
        UrVenue
            .encode_buy(t, U256::from(1), U256::from(1), &ctx())
            .unwrap();
    }

    #[test]
    fn v3_exact_out_sell_uses_amount_in_max_and_amount_out_floor() {
        let d = decode_ur(&tx(include_bytes!("../testdata/ur_v3_exact_out.bin"), 0)).unwrap();
        assert_eq!(d.trades.len(), 1);
        let t = &d.trades[0];
        assert!(t.is_sell);
        assert_eq!(
            t.token,
            address!("8ecea3d0e648db646d824aa51eedeb16ac3d6878")
        );
        assert_eq!(
            t.amount_in,
            U256::from_str_radix("977340646038340734080370", 10).unwrap(),
            "amountInMax"
        );
        assert_eq!(
            t.amount_out_min,
            U256::from(700_000_000_000_000_000u128),
            "amountOut"
        );
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        assert_eq!(hops.len(), 1);
        assert_eq!(hops[0].token_in, t.token);
        assert_eq!(hops[0].token_out, WETH);
        assert_eq!(hops[0].fee, 10_000);
        assert_eq!(
            hops[0].payer,
            address!("D55246642DD114bc21dB98C6f2261161a6158388")
        );
    }

    #[test]
    fn non_ur_selector_does_not_claim() {
        let mut t = tx(include_bytes!("../testdata/ur_wrap_v3_buy.bin"), 0);
        t.to = Address::repeat_byte(0x99);
        assert!(decode_ur(&t).is_none());
        let mut t = tx(&[0xde, 0xad, 0xbe, 0xef], 0);
        t.to = UR_ROUTER;
        assert!(decode_ur(&t).is_none());
    }

    #[test]
    fn v3_path_parses_two_hops_and_rejects_bad_lengths() {
        let a = Address::repeat_byte(1);
        let b = Address::repeat_byte(2);
        let c = Address::repeat_byte(3);
        let mut p = Vec::new();
        p.extend_from_slice(a.as_slice());
        p.extend_from_slice(&[0x00, 0x27, 0x10]);
        p.extend_from_slice(b.as_slice());
        p.extend_from_slice(&[0x00, 0x00, 0x64]);
        p.extend_from_slice(c.as_slice());
        let hops = v3_path(&p).unwrap();
        assert_eq!(hops, vec![(a, b, 10_000), (b, c, 100)]);
        assert!(v3_path(&p[..p.len() - 1]).is_none());
        assert!(v3_path(&p[..20]).is_none());
    }

    const USDG: Address = crate::types::USDG;

    #[test]
    fn v3_v4_chain_buy_is_three_trades_with_one_two_hop_route() {
        let d = decode_ur(&tx(
            include_bytes!("../testdata/ur_v3_v4_chain_buy.bin"),
            4_000_000_000_000_000_000,
        ))
        .unwrap();
        assert_eq!(d.unknown_cmd, 0);
        assert_eq!(d.trades.len(), 3);
        let meme = address!("020bfc650a365f8bb26819deaabf3e21291018b4");
        for t in &d.trades {
            assert!(!t.is_sell);
            assert_eq!(t.token, meme);
            assert_eq!(t.amount_out_min, U256::ZERO);
            assert_eq!(t.min_out_basis, MinOutBasis::AbsoluteFloor);
        }
        assert_eq!(
            d.trades[0].amount_in,
            U256::from(1_200_000_000_000_000_000u128)
        );
        assert_eq!(
            d.trades[1].amount_in,
            U256::from(2_200_000_000_000_000_000u128)
        );
        // third: WETH→USDG on V3 (recipient = router), then V4 SETTLE(CONTRACT_BALANCE) + OPEN_DELTA swap
        assert_eq!(
            d.trades[2].amount_in,
            U256::from(600_000_000_000_000_000u128)
        );
        let Route::Uniswap(h) = &d.trades[2].route else {
            panic!()
        };
        assert_eq!(h.len(), 2);
        assert_eq!(
            (h[0].command_type, h[0].token_in, h[0].token_out, h[0].fee),
            (1, WETH, USDG, 100)
        );
        assert_eq!(
            h[0].payer,
            address!("52e65B17fB6E5BA00Ed806f37Afcd2DaA50271Ca")
        );
        assert_eq!(
            (h[1].command_type, h[1].token_in, h[1].token_out),
            (2, USDG, meme)
        );
        assert_eq!((h[1].fee, h[1].tick_spacing), (2690, 54));
        assert_eq!(h[1].hooks, Address::ZERO);
        assert_eq!(h[1].pool_manager, POOL_MANAGER);
        // the two one-hop V3 buys carry their own CREATE2 pools
        let Route::Uniswap(h0) = &d.trades[0].route else {
            panic!()
        };
        assert_eq!(
            (h0[0].fee, h0[0].payer),
            (10_000, address!("A70fc67C9F69da90B63a0e4C05D229954574E313"))
        );
        let Route::Uniswap(h1) = &d.trades[1].route else {
            panic!()
        };
        assert_eq!(
            (h1[0].fee, h1[0].payer),
            (3_000, address!("d42A491087a15E5afd51FEb3606066Cc152d2b09"))
        );
    }

    #[test]
    fn native_v4_buy_has_zero_token_in_and_sized_amount() {
        let d = decode_ur(&tx(
            include_bytes!("../testdata/ur_native_v4_buy.bin"),
            800_000_000_000_000_000,
        ))
        .unwrap();
        assert_eq!(d.trades.len(), 1);
        let t = &d.trades[0];
        assert!(!t.is_sell);
        assert_eq!(
            t.token,
            address!("b9972ca7188e511174947e3936a5315ac7073277")
        );
        assert_eq!(t.amount_in, U256::from(800_000_000_000_000_000u128));
        assert_eq!(
            t.amount_out_min,
            U256::from_str_radix("828601917813832969484834", 10).unwrap()
        );
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].command_type, 2);
        assert!(h[0].token_in.is_zero());
        assert_eq!(
            (h[0].fee, h[0].tick_spacing, h[0].hooks),
            (2500, 25, Address::ZERO)
        );
    }

    #[test]
    fn v4_v3_sell_chains_and_sizes_open_delta_from_settle() {
        let d = decode_ur(&tx(include_bytes!("../testdata/ur_v4_v3_sell.bin"), 0)).unwrap();
        assert_eq!(d.unknown_cmd, 0);
        assert_eq!(d.trades.len(), 3);
        let meme = address!("edaee44320107caa714baaec486261a87f27022d");
        for t in &d.trades {
            assert!(t.is_sell);
            assert_eq!(t.token, meme);
            assert_eq!(t.amount_out_min, U256::ZERO);
        }
        // V3 exact-in meme→WETH
        assert_eq!(
            d.trades[0].amount_in,
            U256::from_str_radix("1228379595717931077612093", 10).unwrap()
        );
        // V4 sized swap meme→USDG→WETH, two V4 hops
        assert_eq!(
            d.trades[1].amount_in,
            U256::from_str_radix("72257623277525357506593", 10).unwrap()
        );
        let Route::Uniswap(h) = &d.trades[1].route else {
            panic!()
        };
        assert_eq!(
            h.iter().map(|x| x.command_type).collect::<Vec<_>>(),
            vec![2, 2]
        );
        assert_eq!((h[0].fee, h[0].tick_spacing), (21_820, 600));
        assert_eq!((h[1].fee, h[1].tick_spacing), (200, 4));
        // V4 OPEN_DELTA swap sized by the preceding SETTLE(amount, payerIsUser=1),
        // TAKE to router, then V3 CONTRACT_BALANCE USDG→WETH chains on
        assert_eq!(
            d.trades[2].amount_in,
            U256::from_str_radix("144515246555050715013187", 10).unwrap()
        );
        let Route::Uniswap(h) = &d.trades[2].route else {
            panic!()
        };
        assert_eq!(
            h.iter().map(|x| x.command_type).collect::<Vec<_>>(),
            vec![2, 1]
        );
        assert_eq!(
            (h[0].token_in, h[0].token_out, h[0].fee, h[0].tick_spacing),
            (meme, USDG, 9_000, 90)
        );
        assert_eq!((h[1].token_in, h[1].token_out, h[1].fee), (USDG, WETH, 100));
        assert_eq!(
            h[1].payer,
            address!("52e65B17fB6E5BA00Ed806f37Afcd2DaA50271Ca")
        );
    }

    #[test]
    fn v4_exact_out_sell_reads_path_input_first() {
        let d = decode_ur(&tx(include_bytes!("../testdata/ur_v4_exact_out.bin"), 0)).unwrap();
        assert_eq!(d.trades.len(), 1);
        let t = &d.trades[0];
        assert!(
            t.is_sell,
            "path keys are input-first; if this fails the key order is reversed"
        );
        assert_eq!(
            t.token,
            address!("6245e67affa44a23077f0ea7f981a8dc743a0c47")
        );
        assert_eq!(
            t.amount_in,
            U256::from_str_radix("629948480077344682109272", 10).unwrap(),
            "amountInMaximum"
        );
        assert_eq!(
            t.amount_out_min,
            U256::from(1_000_000_000_000_000_000u128),
            "amountOut"
        );
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert_eq!(h.len(), 1);
        assert!(h[0].token_out.is_zero(), "sells for native ETH");
        assert_eq!((h[0].fee, h[0].tick_spacing), (2500, 60));
    }

    #[test]
    fn v4_struct_head_is_five_words_on_this_chain() {
        // Pins spec §1.3. The third head word points at an empty trailing `bytes`.
        let call =
            executeCall::abi_decode(include_bytes!("../testdata/ur_v3_v4_chain_buy.bin"), false)
                .unwrap();
        let i = call
            .commands
            .iter()
            .position(|c| c & 0x3f == CMD_V4_SWAP)
            .unwrap();
        let (actions, params) =
            <(Bytes, Vec<Bytes>)>::abi_decode_params(&call.inputs[i], false).unwrap();
        let j = actions
            .iter()
            .position(|a| *a == ACT_SWAP_EXACT_IN)
            .unwrap();
        let p = &params[j];
        let word = |k: usize| U256::from_be_slice(&p[k * 32..(k + 1) * 32]);
        assert_eq!(word(0), U256::from(0x20));
        assert_eq!(word(2), U256::from(0xa0), "path offset");
        let trailer_off = word(3).to::<usize>();
        assert_eq!(
            U256::from_be_slice(&p[32 + trailer_off..32 + trailer_off + 32]),
            U256::ZERO,
            "empty trailer"
        );
        assert_eq!(
            word(4),
            U256::ZERO,
            "amountIn == OPEN_DELTA on the chained leg"
        );
    }

    fn path_key(out: Address) -> PathKey {
        PathKey {
            intermediateCurrency: out,
            fee: alloy::primitives::Uint::from(3000),
            tickSpacing: alloy::primitives::Signed::try_from(60).unwrap(),
            hooks: Address::ZERO,
            hookData: Bytes::new(),
        }
    }

    fn exact_in_param(currency_in: Address, path: Vec<PathKey>, amount_in: u128) -> Bytes {
        Bytes::from(
            ExactInputParams {
                currencyIn: currency_in,
                path,
                trailer: Bytes::new(),
                amountIn: amount_in,
                amountOutMinimum: 0,
            }
            .abi_encode(),
        )
    }

    fn v4_swap_input(actions: &[u8], params: Vec<Bytes>) -> Bytes {
        Bytes::from((Bytes::copy_from_slice(actions), params).abi_encode_params())
    }

    fn settle_param(currency: Address, amount: U256, payer_is_user: bool) -> Bytes {
        Bytes::from((currency, amount, payer_is_user).abi_encode_params())
    }

    #[test]
    fn cmd_0x20_is_unknown_not_v3_in() {
        let call = executeCall::abi_decode(include_bytes!("../testdata/ur_wrap_v3_buy.bin"), false)
            .unwrap();
        let mut commands = call.commands.to_vec();
        let flipped = commands
            .iter_mut()
            .filter(|c| **c & 0x3f == CMD_V3_IN)
            .map(|c| *c = 0x20)
            .count();
        assert!(flipped >= 1, "fixture must contain V3_IN");
        let input = executeCall {
            commands: Bytes::from(commands),
            inputs: call.inputs,
            deadline: call.deadline,
        }
        .abi_encode();
        let d = decode_ur(&tx(&input, 500_000_000_000_000_000)).expect("still UR execute");
        assert!(
            d.unknown_cmd >= 1,
            "command 0x20 must increment unknown_cmd, not alias to V3_IN via 0x1f"
        );
        assert!(
            d.trades.is_empty(),
            "0x20 must not decode as V3_IN; got {} trades",
            d.trades.len()
        );
    }

    #[test]
    fn exact_in_empty_path_is_unknown_not_hopless_leg() {
        let meme = address!("51fb76be80ab6daaa345d818f4e06441816b4fea");
        let ok = v4_swap_input(
            &[ACT_SWAP_EXACT_IN],
            vec![exact_in_param(WETH, vec![path_key(meme)], 1)],
        );
        let (legs_ok, unknown_ok) = legs_of(&[CMD_V4_SWAP], &[ok]);
        assert_eq!(
            (unknown_ok, legs_ok.len()),
            (0, 1),
            "encoder sanity: sized exact-in with one PathKey"
        );

        let empty = v4_swap_input(
            &[ACT_SWAP_EXACT_IN],
            vec![exact_in_param(WETH, vec![], 1_000_000_000_000_000_000)],
        );
        let (legs, unknown) = legs_of(&[CMD_V4_SWAP], &[empty]);
        assert_eq!(unknown, 1);
        assert!(
            legs.is_empty(),
            "empty PathKey[] must not emit a hopless leg"
        );
    }

    #[test]
    fn second_open_delta_does_not_reuse_settle() {
        let meme = address!("51fb76be80ab6daaa345d818f4e06441816b4fea");
        let amt = U256::from(1_000_000_000_000_000_000u128);
        let input = v4_swap_input(
            &[ACT_SETTLE, ACT_SWAP_EXACT_IN, ACT_SWAP_EXACT_IN],
            vec![
                settle_param(WETH, amt, true),
                exact_in_param(WETH, vec![path_key(meme)], 0),
                exact_in_param(WETH, vec![path_key(meme)], 0),
            ],
        );
        let (legs, unknown) = legs_of(&[CMD_V4_SWAP], &[input]);
        assert_eq!(unknown, 1, "second OPEN_DELTA has no leftover SETTLE");
        assert_eq!(legs.len(), 1);
        assert_eq!(legs[0].amount_in, Some(amt));
    }

    use crate::encode::executeCall as SwapperExecute;
    use crate::index::WarmIndex;
    use crate::types::{Decoded, EncodeCtx, UnadaptedReason};
    use crate::venue::Venue;

    fn ctx() -> EncodeCtx {
        EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        }
    }

    #[test]
    fn first_ur_trade_carries_unknown_cmd() {
        let call = executeCall::abi_decode(include_bytes!("../testdata/ur_wrap_v3_buy.bin"), false)
            .unwrap();
        let mut commands = call.commands.to_vec();
        commands.push(0x22);
        let mut inputs = call.inputs.clone();
        inputs.push(Bytes::new());
        let input = executeCall {
            commands: Bytes::from(commands),
            inputs,
            deadline: call.deadline,
        }
        .abi_encode();
        let feed = tx(&input, 500_000_000_000_000_000);
        let d = decode_ur(&feed).expect("claims");
        assert_eq!(d.unknown_cmd, 1);
        assert_eq!(d.trades.len(), 1);
        let all = UrVenue.decode_all(&feed, &WarmIndex::default());
        let Decoded::Exact(t) = &all[0] else {
            panic!("exact")
        };
        assert_eq!(t.unknown_cmd, 1);
        let row = crate::tape::TapeRow::from_trade(t, "exact", &crate::roster::Decision::WouldFire);
        assert_eq!(row.unknown_cmd, 1);
    }

    #[test]
    fn venue_decode_all_emits_one_exact_per_trade_and_decode_is_first() {
        let t = tx(
            include_bytes!("../testdata/ur_v3_v4_chain_buy.bin"),
            4_000_000_000_000_000_000,
        );
        let all = UrVenue.decode_all(&t, &WarmIndex::default());
        assert_eq!(all.len(), 3);
        assert!(all.iter().all(|d| matches!(d, Decoded::Exact(_))));
        let Decoded::Exact(first) = UrVenue.decode(&t, &WarmIndex::default()) else {
            panic!()
        };
        assert_eq!(first.amount_in, U256::from(1_200_000_000_000_000_000u128));
    }

    #[test]
    fn ur2_router_53bf_is_claimed_and_decodes_v3_buy() {
        let raw = include_bytes!("../testdata/ur2_80c9_0ea0.bin");
        let f = FeedTx {
            tx_hash: B256::repeat_byte(0x0e),
            from: address!("80c9faf6ee0538f7a11be306e73b365bb092b56f"),
            to: UR_ROUTER_2,
            value: U256::from(10_000_000_000_000_000u128),
            input: Bytes::copy_from_slice(raw),
        };
        assert!(UrVenue.claims(UR_ROUTER_2, UR_EXECUTE, &WarmIndex::default()));
        let Decoded::Exact(t) = UrVenue.decode(&f, &WarmIndex::default()) else {
            panic!("exact")
        };
        assert!(!t.is_sell);
        // receipt: Transfer of 0xf1f291e4… from pool 0x05c40dcd… to the leader
        assert_eq!(
            t.token,
            address!("f1f291e44da848dbfc48f268e4e67412d195ba59")
        );
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].command_type, 1);
        assert_eq!(
            h[0].payer,
            address!("05c40dcd228245378d25cfcb69573fecf08e2603")
        );
    }

    #[test]
    fn no_deadline_execute_decodes_native_v4_buy_and_encodes() {
        let idx = WarmIndex::default();
        let raw = include_bytes!("../testdata/ur_c08a_nd_v4_buy.bin");
        assert!(UrVenue.claims(UR_ROUTER, raw[..4].try_into().unwrap(), &idx));
        let mut feed = tx(raw, 129_375_669_981_148_112);
        let Decoded::Exact(t) = UrVenue.decode(&feed, &idx) else {
            panic!("exact")
        };
        assert!(!t.is_sell);
        assert_eq!(t.unknown_cmd, 0);
        assert_eq!(
            t.token,
            address!("951fe06f8059f2a9073fa5d22c775787fda3ed5d")
        );
        assert_eq!(t.amount_in, U256::from(129_375_669_981_148_112u128));
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].command_type, 2);
        assert!(h[0].token_in.is_zero());
        assert_eq!(h[0].token_out, t.token);
        assert_eq!(h[0].hooks, crate::types::PONS_MEME_HOOK);
        assert_eq!(h[0].tick_spacing, 200);
        assert_eq!(h[0].fee, 0);
        let call = UrVenue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .unwrap();
        let dec = SwapperExecute::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(dec.hops.len(), 1);
        assert_eq!(dec.hops[0].kind, 2);
        assert!(dec.hops[0].tokenIn.is_zero());
        feed.to = Address::repeat_byte(0x77);
        assert!(matches!(UrVenue.decode(&feed, &idx), Decoded::None));
    }

    #[test]
    fn no_deadline_execute_joins_stock_v3_with_v4() {
        let idx = WarmIndex::default();
        let pons = crate::types::PONS_MEME_HOOK;
        let spcx = address!("4a0e65a3eccec6dbe60ae065f2e7bb85fae35eea");
        let meme = address!("c0e6a1e1e37129b839ac8ec12a24ceedaf2b13f7");
        let pool = address!("c61284332117c3fb23a2a56cceffd07f7af60029");

        let sell = tx(include_bytes!("../testdata/ur_c08a_nd_v4_v3_sell.bin"), 0);
        let Decoded::Exact(t) = UrVenue.decode(&sell, &idx) else {
            panic!("sell")
        };
        assert!(t.is_sell);
        assert_eq!(t.unknown_cmd, 0);
        assert_eq!(t.token, meme);
        assert_eq!(t.amount_in, U256::from(352_174_370_286_708_175_481_836u128));
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].command_type, 2);
        assert_eq!(h[0].token_in, meme);
        assert_eq!(h[0].token_out, spcx);
        assert_eq!(h[0].hooks, pons);
        assert_eq!(h[1].command_type, 1);
        assert_eq!(h[1].token_in, spcx);
        assert_eq!(h[1].token_out, crate::types::USDG);
        assert_eq!(h[1].fee, 500);
        assert_eq!(h[1].payer, pool);

        let buy = tx(include_bytes!("../testdata/ur_c08a_nd_v3_v4_buy.bin"), 0);
        let Decoded::Exact(t) = UrVenue.decode(&buy, &idx) else {
            panic!("buy")
        };
        assert!(!t.is_sell);
        assert_eq!(t.unknown_cmd, 0);
        assert_eq!(t.token, meme);
        assert_eq!(t.amount_in, U256::from(350_000_000u64));
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].command_type, 1);
        assert_eq!(h[0].token_in, crate::types::USDG);
        assert_eq!(h[0].token_out, spcx);
        assert_eq!(h[0].fee, 500);
        assert_eq!(h[0].payer, pool);
        assert_eq!(h[1].command_type, 2);
        assert_eq!(h[1].token_in, spcx);
        assert_eq!(h[1].token_out, meme);
        assert_eq!(h[1].hooks, pons);
        let call = UrVenue
            .encode_buy(&t, t.amount_in, U256::from(1), &ctx())
            .unwrap();
        let dec = SwapperExecute::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(dec.hops.len(), 2);
        assert_eq!(dec.hops[0].kind, 1);
        assert_eq!(dec.hops[1].kind, 2);
    }

    #[test]
    fn router_204f_deadline_execute_decodes_v4_sell() {
        let idx = WarmIndex::default();
        let raw = include_bytes!("../testdata/ur_204f_v4_exact_in_sell.bin");
        assert!(UrVenue.claims(UR_ROUTER_3, UR_EXECUTE, &idx));
        let mut feed = tx(raw, 0);
        feed.to = UR_ROUTER_3;
        let Decoded::Exact(t) = UrVenue.decode(&feed, &idx) else {
            panic!("exact")
        };
        assert!(t.is_sell);
        assert_eq!(t.unknown_cmd, 0);
        assert_eq!(
            t.token,
            address!("5733507868f46d96907132f98431dceef67c69cc")
        );
        let Route::Uniswap(h) = &t.route else {
            panic!()
        };
        assert!(!h.is_empty());
        assert_eq!(h[0].token_in, t.token);
        assert!(is_funding_asset(h.last().unwrap().token_out));
    }

    #[test]
    fn venue_claims_only_ur_execute_and_unclaimed_is_none() {
        let idx = WarmIndex::default();
        assert!(UrVenue.claims(UR_ROUTER, UR_EXECUTE, &idx));
        assert!(UrVenue.claims(UR_ROUTER, UR_EXECUTE_NO_DEADLINE, &idx));
        assert!(!UrVenue.claims(UR_ROUTER, [0x12, 0x34, 0x56, 0x78], &idx));
        assert!(!UrVenue.claims(crate::e492::E492_ROUTER, UR_EXECUTE, &idx));
        let mut t = tx(include_bytes!("../testdata/ur_wrap_v3_buy.bin"), 0);
        t.to = Address::repeat_byte(0x77);
        assert_eq!(UrVenue.decode_all(&t, &idx).len(), 1);
        assert!(matches!(UrVenue.decode(&t, &idx), Decoded::None));
    }

    #[test]
    fn encode_buy_of_chained_route_is_one_swapper_execute_with_mixed_kinds() {
        let d = decode_ur(&tx(
            include_bytes!("../testdata/ur_v3_v4_chain_buy.bin"),
            4_000_000_000_000_000_000,
        ))
        .unwrap();
        let call = UrVenue
            .encode_buy(
                &d.trades[2],
                U256::from(100_000_000_000_000u128),
                U256::from(1),
                &ctx(),
            )
            .unwrap();
        assert_eq!(call.to, ctx().swapper);
        assert!(
            call.value.is_zero(),
            "never msg.value; float lives in the swapper"
        );
        let dec = SwapperExecute::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(dec.hops.len(), 2);
        assert_eq!(dec.hops[0].kind, 1);
        assert_eq!(
            dec.hops[0].pool,
            address!("52e65B17fB6E5BA00Ed806f37Afcd2DaA50271Ca")
        );
        assert_eq!(dec.hops[1].kind, 2);
        assert_eq!(
            dec.hops[1].fee,
            alloy::primitives::Uint::<24, 1>::from(2690)
        );
        assert_eq!(dec.amountIn, U256::from(100_000_000_000_000u128));
        assert_eq!(dec.minAmountOut, U256::from(1));
    }

    #[test]
    fn encode_buy_of_native_v4_route_keeps_zero_token_in() {
        let d = decode_ur(&tx(
            include_bytes!("../testdata/ur_native_v4_buy.bin"),
            800_000_000_000_000_000,
        ))
        .unwrap();
        let call = UrVenue
            .encode_buy(&d.trades[0], U256::from(1), U256::from(1), &ctx())
            .unwrap();
        let dec = SwapperExecute::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(dec.hops.len(), 1);
        assert_eq!(dec.hops[0].kind, 2);
        assert!(dec.hops[0].tokenIn.is_zero());
    }

    #[test]
    fn every_fixture_trade_encodes_a_buy_or_a_reversed_sell() {
        use crate::types::Position;
        let fixtures: [(&[u8], u128); 6] = [
            (
                include_bytes!("../testdata/ur_wrap_v3_buy.bin"),
                500_000_000_000_000_000,
            ),
            (
                include_bytes!("../testdata/ur_v3_v4_chain_buy.bin"),
                4_000_000_000_000_000_000,
            ),
            (
                include_bytes!("../testdata/ur_native_v4_buy.bin"),
                800_000_000_000_000_000,
            ),
            (include_bytes!("../testdata/ur_v4_v3_sell.bin"), 0),
            (include_bytes!("../testdata/ur_v3_exact_out.bin"), 0),
            (include_bytes!("../testdata/ur_v4_exact_out.bin"), 0),
        ];
        for (bin, value) in fixtures {
            let d = decode_ur(&tx(bin, value)).unwrap();
            for t in &d.trades {
                if t.is_sell {
                    // we exit along our own stored buy route: reverse the decoded sell to stand in for it
                    let Route::Uniswap(hops) = &t.route else {
                        panic!()
                    };
                    let buy_hops: Vec<Hop> = hops
                        .iter()
                        .rev()
                        .map(|h| Hop {
                            token_in: h.token_out,
                            token_out: h.token_in,
                            ..h.clone()
                        })
                        .collect();
                    let p = Position {
                        token: t.token,
                        amount: U256::from(10),
                        funding_asset: buy_hops[0].token_in,
                        route: Route::Uniswap(buy_hops),
                        venue: VenueId::Ur,
                        leader: LEADER,
                        exit_mode: Default::default(),
                        sold: U256::ZERO,
                        carry: U256::ZERO,
                        fill_known: true,
                        claimed: false,
                        pending: None,
                        wallet_index: 0,
                        our_hash: None,
                        pending_fills: Vec::new(),
                        adds_landed: 0,
                        pending_exit: None,
                        pending_exit_close: false,
                        rejected_max_fee_wei: 0,
                        leader_block: None,
                        entry_delta: None,
                        hold_secs: 0,
                        exit_min_out: U256::from(1),
                        outstanding: Vec::new(),
                        exit_reverts: 0,
                        settled_block: None,
                        broadcast_at: None,
                        seen_at: None,
                        cost: U256::ZERO,
                        tp_bps: None,
                        sl_bps: None,
                        sell_after_blocks: None,
                        delayed_sell: None,
                        mark_disarmed: false,
                        tps: Vec::new(),
                        tp_done: 0,
                        pending_tp: false,
                    };
                    UrVenue
                        .encode_sell(&p, U256::from(10), U256::from(1), &ctx())
                        .unwrap();
                } else {
                    UrVenue
                        .encode_buy(t, U256::from(1), U256::from(1), &ctx())
                        .unwrap();
                }
            }
        }
    }

    /// Spec §4.2. Every number here is a decoder property of the 7-day tape.
    /// Changing one is a decoder change and must be made on purpose.
    #[test]
    fn golden_7d_tape_census() {
        use crate::replay::{detect_once, load_replay_text, summarize};
        use crate::roster::{LeaderCfg, Roster};
        use crate::state::DeskState;
        use std::collections::HashMap;

        let txs = load_replay_text(include_str!("../testdata/ur_e90c_7d.jsonl")).unwrap();
        assert_eq!(txs.len(), 1343);

        // Decoder-level: trades, unknown commands, sizes.
        let idx = WarmIndex::default();
        let mut ur_txs = 0usize;
        let mut trades = 0usize;
        let mut buys = 0usize;
        let mut sells = 0usize;
        let mut hooked = 0usize;
        let mut three_hops = 0usize;
        let mut unknown_cmd = 0usize;
        let mut per_tx: HashMap<usize, usize> = HashMap::new();
        let mut zero_amount_in = 0usize;
        for tx in &txs {
            let feed = FeedTx {
                tx_hash: tx.tx_hash,
                from: tx.from,
                to: tx.to.unwrap(),
                value: tx.value,
                input: tx.input.clone(),
            };
            let Some(d) = decode_ur(&feed) else {
                assert!(matches!(UrVenue.decode(&feed, &idx), Decoded::None));
                continue;
            };
            ur_txs += 1;
            unknown_cmd += d.unknown_cmd;
            assert!(
                !d.trades.is_empty(),
                "UR tx {:#x} yielded no trade",
                tx.tx_hash
            );
            *per_tx.entry(d.trades.len()).or_insert(0) += 1;
            for t in &d.trades {
                trades += 1;
                if t.is_sell {
                    sells += 1
                } else {
                    buys += 1
                }
                if t.amount_in.is_zero() {
                    zero_amount_in += 1
                }
                let Route::Uniswap(h) = &t.route else {
                    panic!()
                };
                if h.len() == 3 {
                    three_hops += 1
                }
                if h.iter().any(|x| x.command_type == 2 && !x.hooks.is_zero()) {
                    hooked += 1
                }
                // every route encodes; sells are checked via the reversed-route position in
                // `every_fixture_trade_encodes_a_buy_or_a_reversed_sell`, buys directly here
                if !t.is_sell {
                    UrVenue
                        .encode_buy(t, U256::from(1), U256::from(1), &ctx())
                        .unwrap();
                }
            }
        }
        assert_eq!(ur_txs, 1277);
        assert_eq!(unknown_cmd, 0);
        assert_eq!(zero_amount_in, 0);
        let mut shape: Vec<(usize, usize)> = per_tx.into_iter().collect();
        shape.sort();
        assert_eq!((trades, buys, sells), (2420, 1370, 1050));
        assert_eq!(hooked, 506);
        assert_eq!(three_hops, 523);
        assert_eq!(shape, vec![(1, 532), (2, 424), (3, 248), (4, 69), (5, 4)]);

        // Engine-level: the same tape through detect_once with a him-only roster.
        let mut roster = Roster::default();
        roster.upsert(LEADER, LeaderCfg::with_min_leader_wei(U256::ZERO));
        let mut state = DeskState::default();
        let mut idx = WarmIndex::default();
        let rows = detect_once(&txs, false, &mut roster, &mut state, &mut idx);
        let s = summarize(&rows);
        assert_eq!(s.ur, 2420);
        assert_eq!(s.exact, 2420);
        assert_eq!(s.hooked, 506);
        assert_eq!(s.ur_unknown_cmd, 0);
        assert_eq!(s.multi_trade_txs, 745, "424+248+69+4 txs with >1 UR row");
        assert_eq!(s.none, 66, "non-UR txs are tier none");
        assert_eq!(rows.iter().filter(|r| r.venue.is_none()).count(), 66);
    }

    #[test]
    fn roster_e90c_dust_parses() {
        use crate::replay::load_roster;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/roster_e90c_dust.json");
        let roster = load_roster(Some(&path)).unwrap();
        let cfg = roster.get(LEADER).expect("leader");
        assert_eq!(cfg.min_leader_wei, U256::ZERO);
        assert_eq!(
            cfg.size_by_asset.get(&WETH).copied(),
            Some(U256::from(2_000_000_000_000_000u64))
        );
        assert_eq!(
            cfg.match_cap_by_asset.get(&WETH).copied(),
            Some(U256::from(2_000_000_000_000_000u64))
        );
        assert_eq!(cfg.exit_mode, ExitMode::MirrorProportion);
        assert!(cfg.reentries && cfg.match_leader);
        assert!(cfg.size_by_asset.keys().all(|a| *a == WETH));
    }

    #[test]
    fn roster_e90c_dust_detect_once_sizes_every_buy() {
        use crate::replay::{detect_once, load_replay_text, load_roster, summarize};
        use crate::state::DeskState;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/roster_e90c_dust.json");
        let txs = load_replay_text(include_str!("../testdata/ur_e90c_7d.jsonl")).unwrap();
        let mut roster = load_roster(Some(&path)).unwrap();
        let mut state = DeskState::default();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let rows = detect_once(&txs, false, &mut roster, &mut state, &mut idx);
        let s = summarize(&rows);
        assert_eq!(s.ur, 2420);
        assert_eq!(s.exact, 2420);
        assert_eq!(
            s.patched, 4,
            "leftover native buys the UR venue does not claim"
        );
        assert_eq!(s.skip.get("no_size").copied().unwrap_or(0), 0);
        assert_eq!(
            s.skip.get("unknown").copied().unwrap_or(0),
            62,
            "non-UR txs minus 4 PatchedCopy WouldFire"
        );
        assert!(rows
            .iter()
            .filter(|r| r.venue == Some(VenueId::Ur))
            .all(|r| r.decision != "Skip(Unknown)" && r.decision != "Skip(UnknownCmd)"));
        assert_eq!(s.skip.get("unknown_cmd").copied().unwrap_or(0), 0);
        let buys: Vec<_> = rows
            .iter()
            .filter(|r| {
                r.venue == Some(VenueId::Ur)
                    && r.tier == "exact"
                    && r.decision != "Skip(LeaderSell)"
            })
            .collect();
        assert_eq!(buys.len(), 1370);
        for r in &buys {
            assert!(
                r.decision == "WouldFire"
                    || r.decision == "Skip(AlreadyHeld)"
                    || r.decision == "Skip(NoWallet)",
                "{}",
                r.decision
            );
        }
    }

    #[test]
    fn roster_e90c_dust_paused_is_skip_paused_ur() {
        use crate::replay::{detect_once, load_replay_text, load_roster};
        use crate::state::DeskState;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/roster_e90c_dust.json");
        let txs = load_replay_text(include_str!("../testdata/ur_e90c_7d.jsonl")).unwrap();
        let mut roster = load_roster(Some(&path)).unwrap();
        let mut state = DeskState::default();
        assert!(state.paused);
        let mut idx = WarmIndex::default();
        let rows = detect_once(&txs, false, &mut roster, &mut state, &mut idx);
        let ur: Vec<_> = rows
            .iter()
            .filter(|r| r.venue == Some(VenueId::Ur))
            .collect();
        assert_eq!(ur.len(), 2420);
        assert!(ur.iter().all(|r| r.decision == "Skip(Paused)"));
    }

    #[test]
    fn v4_exact_in_single_native_buy_is_one_trade() {
        const WOOD: Address = address!("6635c082c14b4206751600d96fe50428815c9fa9");
        let d = decode_ur(&tx(
            include_bytes!("../testdata/ur_547dd6_wood_v4_single.bin"),
            90_000_000_000_000_000,
        ))
        .expect("claims");
        assert_eq!(d.unknown_cmd, 0, "06/0c/0f must be modeled");
        assert_eq!(d.trades.len(), 1);
        let t = &d.trades[0];
        assert!(!t.is_sell);
        assert_eq!(t.token, WOOD);
        assert_eq!(t.amount_in, U256::from(90_000_000_000_000_000u128));
        assert_eq!(t.venue, VenueId::Ur);
        UrVenue
            .encode_buy(
                t,
                U256::from(2_000_000_000_000_000u128),
                U256::from(1),
                &ctx(),
            )
            .expect("dust buy must encode");
    }

    #[test]
    fn wrap_v3_v4_chain_buy_is_at_least_one_trade() {
        let d = decode_ur(&tx(
            include_bytes!("../testdata/ur_547dd6_buddy_wrap_v3_v4.bin"),
            90_000_000_000_000_000,
        ))
        .expect("claims");
        assert_eq!(d.unknown_cmd, 0);
        assert!(!d.trades.is_empty(), "WRAP+V3+V4 must yield a buy");
        assert!(d.trades.iter().any(|t| !t.is_sell));
        assert_eq!(
            d.trades[0].amount_in,
            U256::from(90_000_000_000_000_000u128)
        );
    }

    /// 0x80c9… sent-tx tape (Alchemy external, 2026-07-01 → 2026-09-04, 866 txs).
    /// He is **not** a UR leader. Most flow is GMGN + the 0x39ecce49 hop-array
    /// family (now claimed by `x39`). Direct-decode facts only; the per-selector
    /// exact/reasoned/pending census lives in `coverage::T_80C9`.
    #[test]
    fn leader_80c9_tape_census() {
        use crate::gmgn::GmgnVenue;
        use crate::replay::load_replay_text;
        use std::collections::HashMap;

        let txs = load_replay_text(include_str!("../testdata/leader_80c9_sent.jsonl")).unwrap();
        assert_eq!(txs.len(), 866);

        let idx = WarmIndex::default();
        let mut by_sel: HashMap<[u8; 4], usize> = HashMap::new();
        let mut gmgn_exact = 0usize;
        let mut ur_claimed = 0usize;
        let mut ur_trades = 0usize;
        let mut sel39 = 0usize;
        for tx in &txs {
            let feed = FeedTx {
                tx_hash: tx.tx_hash,
                from: tx.from,
                to: tx.to.unwrap_or_default(),
                value: tx.value,
                input: tx.input.clone(),
            };
            let sel = feed.selector();
            *by_sel.entry(sel).or_insert(0) += 1;
            if sel == [0x39, 0xec, 0xce, 0x49] {
                sel39 += 1;
            }
            if matches!(GmgnVenue.decode(&feed, &idx), Decoded::Exact(_)) {
                gmgn_exact += 1;
            }
            if let Some(d) = decode_ur(&feed) {
                ur_claimed += 1;
                ur_trades += d.trades.len();
            }
        }
        assert_eq!(gmgn_exact, 276, "every GMGN swap must Exact");
        assert_eq!(sel39, 490, "0x39ecce49 family is the missing venue");
        assert_eq!(ur_claimed, 3, "UR 8876 ×1 + UR2 53bf ×2 on the sent tape");
        assert!(ur_trades >= 3);
        let _ = by_sel;
    }

    #[test]
    fn x39ecce49_80c9_fixtures_are_unclaimed() {
        // Gate for the next venue. These three shapes are the majority of
        // 0x80c9… flow. Today every venue returns None; a 0x39ecce49 decoder
        // must flip all three to Exact before he is rostered.
        let idx = WarmIndex::default();
        let cases: &[(&[u8], u128)] = &[
            (
                include_bytes!("../testdata/x39_80c9_buy_ur_hop.bin"),
                250_000_000_000_000_000,
            ),
            (include_bytes!("../testdata/x39_80c9_sell_ur_hop.bin"), 0),
            (
                include_bytes!("../testdata/x39_80c9_buy_caf681_2hop.bin"),
                500_960_000_000_000_000,
            ),
        ];
        for (bin, value) in cases {
            let feed = FeedTx {
                tx_hash: B256::repeat_byte(0x39),
                from: address!("80c9faf6ee0538f7a11be306e73b365bb092b56f"),
                to: address!("1319402928807ca1188014bd55f43c63eb794f2d"),
                value: U256::from(*value),
                input: Bytes::copy_from_slice(bin),
            };
            assert_eq!(feed.selector(), [0x39, 0xec, 0xce, 0x49]);
            assert!(
                decode_ur(&feed).is_none(),
                "UR venue must not claim 0x39ecce49"
            );
            assert!(matches!(
                crate::gmgn::GmgnVenue.decode(&feed, &idx),
                Decoded::None
            ));
            assert!(matches!(
                crate::e492::E492Venue.decode(&feed, &idx),
                Decoded::None
            ));
            assert!(matches!(
                crate::pons::PonsVenue.decode(&feed, &idx),
                Decoded::None
            ));
        }
    }

    fn ur_test_position(t: &LeaderTrade) -> Position {
        use crate::types::Position;
        let Route::Uniswap(hops) = &t.route else {
            panic!("uniswap route")
        };
        let (route, funding_asset) = if t.is_sell {
            let buy_hops: Vec<Hop> = hops
                .iter()
                .rev()
                .map(|h| Hop {
                    token_in: h.token_out,
                    token_out: h.token_in,
                    ..h.clone()
                })
                .collect();
            (Route::Uniswap(buy_hops.clone()), buy_hops[0].token_in)
        } else {
            (t.route.clone(), hops[0].token_in)
        };
        Position {
            token: t.token,
            amount: U256::from(10),
            funding_asset,
            route,
            venue: VenueId::Ur,
            leader: t.leader,
            exit_mode: Default::default(),
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 0,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        }
    }

    #[test]
    fn ur_40e56_sells_are_exact_or_reasoned() {
        let idx = WarmIndex::default();
        let bins: &[&[u8]] = &[
            include_bytes!("../testdata/ur_40e56_sell_0.bin"),
            include_bytes!("../testdata/ur_40e56_sell_1.bin"),
            include_bytes!("../testdata/ur_40e56_sell_2.bin"),
            include_bytes!("../testdata/ur_40e56_sell_3.bin"),
            include_bytes!("../testdata/ur_40e56_sell_4.bin"),
        ];
        for (i, bin) in bins.iter().enumerate() {
            let f = FeedTx {
                tx_hash: B256::repeat_byte(i as u8),
                from: address!("40e56fa7759c1bdc67764fcd76c8ee7bc9486c08"),
                to: UR_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(bin),
            };
            assert!(UrVenue.claims(f.to, f.selector(), &idx));
            let rows = UrVenue.decode_all(&f, &idx);
            let exact = rows.iter().any(|r| matches!(r, Decoded::Exact(_)));
            if exact {
                for r in &rows {
                    let Decoded::Exact(t) = r else { panic!() };
                    assert!(t.is_sell);
                    UrVenue
                        .encode_sell(&ur_test_position(t), U256::from(1), U256::from(1), &ctx())
                        .unwrap_or_else(|e| panic!("sell {i} encode {e:?}"));
                }
            } else {
                assert!(
                    matches!(rows.as_slice(), [Decoded::None]),
                    "sell {i} must be None or Exact"
                );
                let r = UrVenue.unadapted(&f).expect("claimed empty UR must reason");
                assert!(
                    r == UnadaptedReason::TokenMismatch || r == UnadaptedReason::UnknownOp,
                    "sell {i} {r:?}"
                );
            }
        }
    }

    #[test]
    fn ur_unwrap_only_execute_is_reasoned_not_unknown() {
        let f = FeedTx {
            tx_hash: B256::repeat_byte(0x0c),
            from: address!("40e56fa7759c1bdc67764fcd76c8ee7bc9486c08"),
            to: UR_ROUTER,
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/ur_40e56_sell_2.bin")),
        };
        if matches!(
            UrVenue.decode_all(&f, &WarmIndex::default()).as_slice(),
            [Decoded::None]
        ) {
            assert!(UrVenue.unadapted(&f).is_some());
        }
    }
}
