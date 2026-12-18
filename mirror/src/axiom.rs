//! Axiom `execute`. Claim is `(to, selector)` on either execute router.
use crate::create2::v3_pool;
use crate::encode::{caps, encode_uniswap_buy, encode_uniswap_sell};
use crate::index::WarmIndex;
use crate::types::{
    is_funding_asset, Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, Hop, LeaderTrade, MinOutBasis,
    Position, Route, UnadaptedReason, VenueId, POOL_MANAGER,
};
use crate::venue::Venue;
use alloy::primitives::{address, Address, Bytes, U256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};

pub const AXIOM_ROUTER: Address = address!("4a86009a36fcec5aa341ffceb3205a911fcf6f60");
pub const AXIOM_ROUTER_2: Address = address!("9689992f5b5c09447f15906d8d11214944488341");
pub const AXIOM_EXECUTE: [u8; 4] = [0x3e, 0x0f, 0x9c, 0x3c];

fn is_axiom_execute(to: Address, selector: [u8; 4]) -> bool {
    selector == AXIOM_EXECUTE && (to == AXIOM_ROUTER || to == AXIOM_ROUTER_2)
}

sol! {
    function execute(bytes commands, bytes[] inputs, uint256 deadline) external payable;
}

const CMD_FEE: u8 = 0x05;
const CMD_SWEEP: u8 = 0x04;
const CMD_SKIP_23: u8 = 0x23;
const CMD_SKIP_24: u8 = 0x24;
const CMD_V3: u8 = 0x00;
const CMD_V3_22: u8 = 0x22;
const CMD_V3_1A: u8 = 0x1a;
const CMD_V4: u8 = 0x19;
const CMD_08: u8 = 0x08;
const CMD_10: u8 = 0x10;
const CMD_1B: u8 = 0x1b;
const CMD_1C: u8 = 0x1c;
const CMD_31: u8 = 0x31;
const CMD_36: u8 = 0x36;
const CMD_37: u8 = 0x37;
const CMD_38: u8 = 0x38;
const CMD_39: u8 = 0x39;
const CMD_3A: u8 = 0x3a;

#[derive(Debug, Clone, PartialEq, Eq)]
enum CmdClass {
    Skip,
    Hop,
    Reason(UnadaptedReason),
}

fn is_likely_abi_offset(v: i32, input_len: usize) -> bool {
    let u = v as usize;
    u >= 32 && u <= input_len.saturating_add(64) && v % 32 == 0 && u <= 0x400
}

fn address_is_plausible_token(a: Address) -> bool {
    if a.is_zero() {
        return true;
    }
    let val = U256::from_be_slice(a.as_slice());
    if val < U256::from(1_000_000) {
        return false;
    }
    let b = a.as_slice();
    !(b.starts_with(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]) && b[11] >= 0x80)
}

fn v3_hops_plausible(hops: &[Hop]) -> bool {
    hops.iter().all(|h| {
        h.fee != 0
            && address_is_plausible_token(h.token_in)
            && address_is_plausible_token(h.token_out)
            && !h.token_out.is_zero()
    })
}

fn v3_hops_if_real(input: &[u8]) -> Option<Vec<Hop>> {
    let hops = v3_hops_from_input(input)?;
    v3_hops_plausible(&hops).then_some(hops)
}

fn blob_has_token_pair(input: &[u8]) -> bool {
    let mut tokens = 0usize;
    for w in 0..input.len() / 32 {
        let Some(a) = word_addr(input, w) else {
            continue;
        };
        if !a.is_zero() && address_is_plausible_token(a) {
            tokens += 1;
            if tokens >= 2 {
                return true;
            }
        }
    }
    false
}

fn classify_cmd(cmd: u8, input: &[u8]) -> Option<CmdClass> {
    Some(match cmd {
        CMD_FEE | CMD_SWEEP | CMD_SKIP_23 | CMD_SKIP_24 => CmdClass::Skip,
        CMD_V3 | CMD_V3_1A => {
            if input.is_empty() {
                CmdClass::Skip
            } else if v3_hops_if_real(input).is_some() {
                CmdClass::Hop
            } else if cmd == CMD_V3_1A && v4_has_tokens_and_tick_at(input, 0, 1) {
                CmdClass::Hop
            } else {
                CmdClass::Reason(UnadaptedReason::UnknownOp)
            }
        }
        CMD_V3_22 => {
            if input.is_empty() {
                CmdClass::Skip
            } else if v3_hops_if_real(input).is_some() {
                CmdClass::Hop
            } else {
                CmdClass::Skip
            }
        }
        CMD_10 => {
            if input.is_empty() {
                CmdClass::Skip
            } else if v3_hops_if_real(input).is_some() {
                CmdClass::Hop
            } else if v4_has_tokens_and_tick(input) {
                CmdClass::Hop
            } else if blob_has_token_pair(input) {
                CmdClass::Reason(UnadaptedReason::NoPoolInCalldata)
            } else {
                CmdClass::Reason(UnadaptedReason::UnknownOp)
            }
        }
        CMD_V4 => {
            if input.is_empty() {
                CmdClass::Skip
            } else if v4_pair_words(input).is_some() {
                CmdClass::Hop
            } else {
                CmdClass::Reason(UnadaptedReason::UnknownOp)
            }
        }
        CMD_08 => {
            if input.is_empty() {
                CmdClass::Skip
            } else if v3_hops_if_real(input).is_some() {
                CmdClass::Hop
            } else if v4_has_tokens_and_tick(input) {
                CmdClass::Hop
            } else if blob_has_token_pair(input) {
                CmdClass::Reason(UnadaptedReason::NoPoolInCalldata)
            } else {
                CmdClass::Reason(UnadaptedReason::UnknownOp)
            }
        }
        CMD_37 => {
            if input.is_empty() {
                CmdClass::Skip
            } else if !caps().pons_curve {
                CmdClass::Reason(UnadaptedReason::CurveHopB1)
            } else {
                CmdClass::Hop
            }
        }
        // Curve sell `(address token, uint256 tokensIn, uint256 minOut)`. Not gated
        // on `caps().pons_curve`: we never encode a buy from it, and a held kind-3
        // position needs to see the leader's exit for `mirror_proportion`.
        CMD_38 => {
            if input.is_empty() {
                CmdClass::Skip
            } else {
                CmdClass::Hop
            }
        }
        CMD_31 => {
            if input.is_empty() {
                CmdClass::Skip
            } else {
                CmdClass::Reason(UnadaptedReason::NoPoolInCalldata)
            }
        }
        CMD_1B | CMD_1C | CMD_36 | CMD_39 | CMD_3A => CmdClass::Skip,
        _ => return None,
    })
}

pub struct AxiomDecode {
    pub trades: Vec<LeaderTrade>,
    pub reason: Option<UnadaptedReason>,
}

/// Packed V3 path `token(20) fee(3) token(20) [fee(3) token(20)]*`.
fn v3_path(path: &[u8]) -> Option<Vec<(Address, Address, u32)>> {
    if path.len() < 43 || (path.len() - 20) % 23 != 0 {
        return None;
    }
    let mut hops = Vec::new();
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

fn v3_hops_from_path(path: &[u8]) -> Option<Vec<Hop>> {
    Some(
        v3_path(path)?
            .into_iter()
            .map(|(i, o, f)| Hop {
                command_type: 1,
                token_in: i,
                token_out: o,
                fee: f,
                tick_spacing: 0,
                hooks: Address::ZERO,
                payer: v3_pool(i, o, f),
                pool_manager: Address::ZERO,
                execute_in_phase2: true,
            })
            .collect(),
    )
}

/// `v3_path` on the longest valid packed prefix `43 + 23*n` of a `bytes` payload.
fn v3_hops_from_path_bytes(payload: &[u8]) -> Option<Vec<Hop>> {
    if payload.len() < 43 {
        return None;
    }
    let max_legs = (payload.len().saturating_sub(20)) / 23;
    for legs in (1..=max_legs).rev() {
        let len = 20 + 23 * legs;
        if let Some(h) = v3_hops_from_path(&payload[..len]) {
            return Some(h);
        }
    }
    None
}

fn word_usize(input: &[u8], w: usize) -> Option<usize> {
    let v = word_u256(input, w)?;
    if v.bit_len() > usize::BITS as usize {
        return None;
    }
    Some(v.to::<usize>())
}

fn dyn_bytes_at(input: &[u8], rel: usize) -> Option<Vec<u8>> {
    if rel + 32 > input.len() {
        return None;
    }
    let len = word_usize(input, rel / 32)?;
    let start = rel + 32;
    input
        .get(start..start.checked_add(len)?)
        .map(|s| s.to_vec())
}

fn v3_hops_from_input(input: &[u8]) -> Option<Vec<Hop>> {
    if let Ok((_, _, _, path, _)) =
        <(Address, U256, U256, Bytes, bool)>::abi_decode_params(input, false)
    {
        if let Some(h) = v3_hops_from_path_bytes(path.as_ref()) {
            return Some(h);
        }
    }
    let rel = word_usize(input, 3)?;
    if rel == 0 || rel % 32 != 0 || rel >= input.len() {
        return None;
    }
    let payload = dyn_bytes_at(input, rel)?;
    v3_hops_from_path_bytes(&payload)
}

fn v3_amount_out_min(input: &[u8]) -> Option<U256> {
    <(Address, U256, U256, Bytes, bool)>::abi_decode_params(input, false)
        .ok()
        .map(|(_, _, min, _, _)| min)
}

fn word_addr(input: &[u8], i: usize) -> Option<Address> {
    let off = i * 32;
    let w = input.get(off..off + 32)?;
    Some(Address::from_slice(&w[12..32]))
}

fn word_u256(input: &[u8], i: usize) -> Option<U256> {
    let off = i * 32;
    Some(U256::from_be_slice(input.get(off..off + 32)?))
}

fn hook_in_blob(inputs: &[Bytes]) -> Option<Address> {
    const HOOK: Address = address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044");
    for inp in inputs {
        for chunk in inp.windows(20) {
            if chunk == HOOK.as_slice() {
                return Some(HOOK);
            }
        }
    }
    None
}

fn v4_has_tokens_and_tick(input: &[u8]) -> bool {
    v4_pair_words(input).is_some()
}

/// V4 PoolKey currencies sit at words 0/1. Words 1/2 only work when fee is 0
/// (the fee word then looks like native ETH). Prefer 0/1 so `0x800000` fee is
/// not read as a token.
fn v4_pair_words(input: &[u8]) -> Option<(usize, usize)> {
    if v4_has_tokens_and_tick_at(input, 0, 1) {
        Some((0, 1))
    } else if v4_has_tokens_and_tick_at(input, 1, 2) {
        Some((1, 2))
    } else {
        None
    }
}

fn v4_has_tokens_and_tick_at(input: &[u8], c0_w: usize, c1_w: usize) -> bool {
    let Some(c0) = word_addr(input, c0_w) else {
        return false;
    };
    let Some(c1) = word_addr(input, c1_w) else {
        return false;
    };
    let Some(tick) = word_u256(input, 3).and_then(|t| i32::try_from(t).ok()) else {
        return false;
    };
    address_is_plausible_token(c0)
        && address_is_plausible_token(c1)
        && c0 != c1
        && (!c0.is_zero() || !c1.is_zero())
        && tick > 0
        && !is_likely_abi_offset(tick, input.len())
}

fn v4_direction(c0: Address, c1: Address, prev: Option<Address>) -> Option<(Address, Address)> {
    match (is_funding_asset(c0), is_funding_asset(c1)) {
        (true, false) => Some((c0, c1)),
        (false, true) => Some((c1, c0)),
        (false, false) => {
            let prev = prev?;
            if c0 == prev && c1 != prev {
                Some((c0, c1))
            } else if c1 == prev && c0 != prev {
                Some((c1, c0))
            } else {
                None
            }
        }
        (true, true) => None,
    }
}

fn v4_hop_from_pair(
    input: &[u8],
    c0_w: usize,
    c1_w: usize,
    all_inputs: &[Bytes],
    prev: Option<Address>,
) -> Option<Hop> {
    let c0 = word_addr(input, c0_w)?;
    let c1 = word_addr(input, c1_w)?;
    let (token_in, token_out) = v4_direction(c0, c1, prev)?;
    let tick = i32::try_from(word_u256(input, 3)?).ok()?;
    if tick <= 0 {
        return None;
    }
    let hook = word_addr(input, 4)
        .filter(|h| !h.is_zero())
        .or_else(|| hook_in_blob(all_inputs))?;
    if hook.is_zero() {
        return None;
    }
    Some(Hop {
        command_type: 2,
        token_in,
        token_out,
        fee: 0,
        tick_spacing: tick,
        hooks: hook,
        payer: Address::ZERO,
        pool_manager: POOL_MANAGER,
        execute_in_phase2: true,
    })
}

fn hops_contiguous(hops: &[Hop]) -> bool {
    hops.windows(2).all(|w| w[0].token_out == w[1].token_in)
}

fn drop_funding_to_funding(mut hops: Vec<Hop>) -> Vec<Hop> {
    while let Some(h) = hops.last() {
        if is_funding_asset(h.token_in) && is_funding_asset(h.token_out) {
            hops.pop();
        } else {
            break;
        }
    }
    hops
}

fn min_out_basis(min: U256) -> MinOutBasis {
    if min.is_zero() || min == U256::from(1) {
        MinOutBasis::AbsoluteFloor
    } else {
        MinOutBasis::Implied
    }
}

fn curve_hop(token_in: Address, token_out: Address) -> Hop {
    Hop {
        command_type: 3,
        token_in,
        token_out,
        fee: 0,
        tick_spacing: 0,
        hooks: Address::ZERO,
        payer: Address::ZERO,
        pool_manager: Address::ZERO,
        execute_in_phase2: true,
    }
}

fn curve_buy_from_37(input: &[u8]) -> Option<(Address, U256)> {
    let token = word_addr(input, 0)?;
    if token.is_zero() || !address_is_plausible_token(token) || is_funding_asset(token) {
        return None;
    }
    let min = word_u256(input, 1)?;
    Some((token, min))
}

/// `0x38` blob: `(address token, uint256 tokensIn, uint256 minOut)`. `w1` is
/// the leader's Transfer amount on the receipt (fa3e33, 2026-09-10).
fn curve_sell_from_38(input: &[u8]) -> Option<(Address, U256, U256)> {
    let token = word_addr(input, 0)?;
    if token.is_zero() || !address_is_plausible_token(token) || is_funding_asset(token) {
        return None;
    }
    let tokens_in = word_u256(input, 1)?;
    let min_out = word_u256(input, 2)?;
    Some((token, tokens_in, min_out))
}

/// A sell opcode is present in an Axiom `execute`. Reads the command bytes
/// only, never `tx.value`: `0x38` is the curve sell; `0x1a` is the V4 sell
/// unless its blob is a real V3 path (router-1 layout). `None` when the
/// calldata is not an `execute`. PatchedCopy uses this so a sell that happens
/// to carry ETH above the `0x05` tip is still refused.
pub fn commands_include_sell(input: &[u8]) -> Option<bool> {
    if input.len() < 4 || input[..4] != AXIOM_EXECUTE {
        return None;
    }
    let call = executeCall::abi_decode_raw(&input[4..], false).ok()?;
    Some(call.commands.iter().copied().enumerate().any(|(i, cmd)| {
        let blob = call.inputs.get(i).map(|b| b.as_ref()).unwrap_or(&[][..]);
        match cmd {
            CMD_38 => true,
            CMD_V3_1A => !blob.is_empty() && v3_hops_if_real(blob).is_none(),
            _ => false,
        }
    }))
}

fn trade_from_hops(
    tx: &FeedTx,
    hops: Vec<Hop>,
    amount_out_min: U256,
    tip: U256,
    sell_amount_in: Option<U256>,
) -> Result<LeaderTrade, UnadaptedReason> {
    if hops.is_empty() || !hops_contiguous(&hops) {
        return Err(UnadaptedReason::UnknownOp);
    }
    let first = hops.first().unwrap().token_in;
    let last = hops.last().unwrap().token_out;
    let (is_sell, token) = match (is_funding_asset(first), is_funding_asset(last)) {
        (true, false) => (false, last),
        (false, true) => (true, first),
        _ => return Err(UnadaptedReason::TokenMismatch),
    };
    let amount_in = if is_sell {
        match sell_amount_in.filter(|a| !a.is_zero()) {
            Some(a) => a,
            None => return Err(UnadaptedReason::TokenMismatch),
        }
    } else if tx.value > tip {
        if hops.first().is_some_and(|h| h.command_type == 3) {
            tx.value - tip
        } else {
            tx.value
        }
    } else {
        return Err(UnadaptedReason::TokenMismatch);
    };
    Ok(LeaderTrade {
        tx_hash: tx.tx_hash,
        leader: tx.from,
        venue: VenueId::Axiom,
        token,
        amount_in,
        amount_out_min,
        min_out_basis: min_out_basis(amount_out_min),
        route: Route::Uniswap(hops),
        is_sell,
        unknown_cmd: 0,
    })
}

fn decode_axiom(tx: &FeedTx) -> Option<AxiomDecode> {
    if !is_axiom_execute(tx.to, tx.selector()) {
        return None;
    }
    let call = executeCall::abi_decode_raw(&tx.input[4..], false).ok()?;
    let mut hops: Vec<Hop> = Vec::new();
    let mut amount_out_min = U256::ZERO;
    let mut tip = U256::ZERO;
    let mut sell_amount_in = None;
    for (i, cmd) in call.commands.iter().copied().enumerate() {
        let input = call.inputs.get(i).map(|b| b.as_ref()).unwrap_or(&[][..]);
        match classify_cmd(cmd, input) {
            None => {
                return Some(AxiomDecode {
                    trades: Vec::new(),
                    reason: Some(UnadaptedReason::UnknownOp),
                });
            }
            Some(CmdClass::Skip) => {
                if cmd == CMD_FEE {
                    if let Some(w) = word_u256(input, 2) {
                        tip = w;
                    }
                }
            }
            Some(CmdClass::Reason(r)) => {
                return Some(AxiomDecode {
                    trades: Vec::new(),
                    reason: Some(r),
                });
            }
            Some(CmdClass::Hop) => {
                if cmd == CMD_37 {
                    let Some((token, min)) = curve_buy_from_37(input) else {
                        return Some(AxiomDecode {
                            trades: Vec::new(),
                            reason: Some(UnadaptedReason::NoPoolInCalldata),
                        });
                    };
                    amount_out_min = min;
                    hops.push(curve_hop(Address::ZERO, token));
                    continue;
                }
                if cmd == CMD_38 {
                    let Some((token, tokens_in, min)) = curve_sell_from_38(input) else {
                        return Some(AxiomDecode {
                            trades: Vec::new(),
                            reason: Some(UnadaptedReason::NoPoolInCalldata),
                        });
                    };
                    amount_out_min = min;
                    sell_amount_in = Some(tokens_in);
                    hops.push(curve_hop(token, Address::ZERO));
                    continue;
                }
                if let Some(h) = v3_hops_if_real(input) {
                    if let Some(min) = v3_amount_out_min(input) {
                        amount_out_min = min;
                    }
                    hops.extend(h);
                } else {
                    let pair = v4_pair_words(input);
                    let Some((c0_w, c1_w)) = pair else {
                        return Some(AxiomDecode {
                            trades: Vec::new(),
                            reason: Some(UnadaptedReason::UnknownOp),
                        });
                    };
                    if hook_in_blob(&call.inputs).is_none()
                        && word_addr(input, 4).filter(|h| !h.is_zero()).is_none()
                    {
                        return Some(AxiomDecode {
                            trades: Vec::new(),
                            reason: Some(UnadaptedReason::NoPoolInCalldata),
                        });
                    }
                    let prev = hops.last().map(|h| h.token_out);
                    match v4_hop_from_pair(input, c0_w, c1_w, &call.inputs, prev) {
                        Some(mut h) => {
                            if cmd == CMD_V3_1A {
                                std::mem::swap(&mut h.token_in, &mut h.token_out);
                                sell_amount_in = word_u256(input, 5);
                            } else if !is_funding_asset(h.token_in)
                                && !is_funding_asset(h.token_out)
                            {
                                if let Some(m) = word_u256(input, 5) {
                                    if !m.is_zero() {
                                        amount_out_min = m;
                                    }
                                }
                            }
                            hops.push(h);
                        }
                        None => {
                            return Some(AxiomDecode {
                                trades: Vec::new(),
                                reason: Some(UnadaptedReason::NoPoolInCalldata),
                            });
                        }
                    }
                }
            }
        }
    }
    hops = drop_funding_to_funding(hops);
    match trade_from_hops(tx, hops, amount_out_min, tip, sell_amount_in) {
        Ok(t) => Some(AxiomDecode {
            trades: vec![t],
            reason: None,
        }),
        Err(r) => Some(AxiomDecode {
            trades: Vec::new(),
            reason: Some(r),
        }),
    }
}

pub struct AxiomVenue;

impl Venue for AxiomVenue {
    fn id(&self) -> VenueId {
        VenueId::Axiom
    }
    fn claims(&self, to: Address, selector: [u8; 4], _idx: &WarmIndex) -> bool {
        is_axiom_execute(to, selector)
    }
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
        match decode_axiom(tx) {
            Some(d) if !d.trades.is_empty() => d.trades.into_iter().map(Decoded::Exact).collect(),
            Some(_) | None => vec![Decoded::None],
        }
    }
    fn unadapted(&self, tx: &FeedTx) -> Option<UnadaptedReason> {
        if !self.claims(tx.to, tx.selector(), &WarmIndex::default()) {
            return None;
        }
        match decode_axiom(tx) {
            None => Some(UnadaptedReason::UnknownOp),
            Some(d) if d.trades.is_empty() => d.reason.or(Some(UnadaptedReason::UnknownOp)),
            Some(_) => None,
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
    use crate::encode::{with_caps, SwapperCaps};
    use crate::index::WarmIndex;
    use crate::replay::default_venues;
    use crate::types::{Decoded, FeedTx, Position, UnadaptedReason, VenueId};
    use crate::ur::{UR_EXECUTE, UR_ROUTER};
    use crate::venue::Venue;
    use alloy::primitives::{address, Bytes, B256, U256};

    fn feed(to: alloy::primitives::Address, sel: [u8; 4]) -> FeedTx {
        let mut input = sel.to_vec();
        input.extend_from_slice(&[0u8; 64]);
        FeedTx {
            tx_hash: B256::ZERO,
            from: address!("40e56fa7759c1bdc67764fcd76c8ee7bc9486c08"),
            to,
            value: U256::from(1),
            input: Bytes::from(input),
        }
    }

    fn axiom_tx(bin: &[u8], value: u128) -> FeedTx {
        axiom_tx_on(AXIOM_ROUTER, bin, value)
    }

    fn axiom_tx_on(to: Address, bin: &[u8], value: u128) -> FeedTx {
        FeedTx {
            tx_hash: B256::repeat_byte(0x40),
            from: address!("7f08779b038a081ededc171a6401d54c7db41ee5"),
            to,
            value: U256::from(value),
            input: Bytes::copy_from_slice(bin),
        }
    }

    fn ctx() -> EncodeCtx {
        EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        }
    }

    #[test]
    fn axiom_nocol_is_reasoned_not_unknown() {
        let f = axiom_tx(
            include_bytes!("../testdata/axiom_40e56_nocol.bin"),
            21_000_000_000_000_000,
        );
        let rows = AxiomVenue.decode_all(&f, &WarmIndex::default());
        assert!(matches!(rows.as_slice(), [Decoded::None]));
        assert_eq!(
            AxiomVenue.unadapted(&f),
            Some(UnadaptedReason::CurveHopB1),
            "40e56 nocol is Axiom 0x37; caps-off is CurveHopB1, not a missing pool"
        );
    }

    #[test]
    fn axiom_execute_abi_decodes_buy_fixture() {
        let f = axiom_tx(
            include_bytes!("../testdata/axiom_40e56_buy.bin"),
            97_932_079_550_000_000,
        );
        assert!(AxiomVenue.claims(f.to, f.selector(), &WarmIndex::default()));
        let rows = AxiomVenue.decode_all(&f, &WarmIndex::default());
        assert!(matches!(rows.as_slice(), [Decoded::Exact(_)]));
        assert_eq!(AxiomVenue.unadapted(&f), None);
    }

    #[test]
    fn axiom_v4_buy_is_exact_and_encodes() {
        let f = axiom_tx(
            include_bytes!("../testdata/axiom_40e56_buy.bin"),
            97_932_079_550_000_000,
        );
        let Decoded::Exact(t) = AxiomVenue.decode(&f, &WarmIndex::default()) else {
            panic!("expected Exact");
        };
        assert!(!t.is_sell);
        assert_eq!(t.venue, VenueId::Axiom);
        assert_eq!(
            t.token,
            address!("c5b9173b3be052ea64ef53f0383610e2dfb55da4")
        );
        assert_eq!(t.amount_in, U256::from(97_932_079_550_000_000u128));
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        assert_eq!(hops.len(), 1);
        assert_eq!(hops[0].command_type, 2);
        assert!(hops[0].token_in.is_zero());
        assert_eq!(hops[0].tick_spacing, 200);
        assert_eq!(
            hops[0].hooks,
            address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044")
        );
        AxiomVenue
            .encode_buy(
                &t,
                U256::from(2_000_000_000_000_000u128),
                U256::from(1),
                &ctx(),
            )
            .expect("encode");
    }

    #[test]
    fn axiom_c255_0522000019_is_exact_8cd7_v3_v3_v4() {
        let f = axiom_tx_on(
            AXIOM_ROUTER_2,
            include_bytes!("../testdata/axiom_c255_0522000019.bin"),
            101_000_000_000_000_000,
        );
        let Decoded::Exact(t) = AxiomVenue.decode(&f, &WarmIndex::default()) else {
            panic!(
                "expected Exact, got {:?} unadapted={:?}",
                AxiomVenue.decode(&f, &WarmIndex::default()),
                AxiomVenue.unadapted(&f)
            );
        };
        assert!(!t.is_sell);
        assert_eq!(t.venue, VenueId::Axiom);
        assert_eq!(
            t.token,
            address!("8cd7f3fc403d90195ea87cfe77df3cf0d488d013")
        );
        assert_eq!(t.amount_in, U256::from(101_000_000_000_000_000u128));
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        assert_eq!(
            hops.iter().map(|h| h.command_type).collect::<Vec<_>>(),
            vec![1, 1, 2]
        );
        assert_eq!(hops[0].token_in, crate::types::WETH);
        assert_eq!(hops[0].token_out, crate::types::USDG);
        assert_eq!(hops[0].fee, 100);
        assert_eq!(
            hops[1].token_out,
            address!("4e62068525ab11fe768e29dfd00ef909b9803016")
        );
        assert_eq!(hops[1].fee, 3000);
        assert_eq!(
            hops[2].token_in,
            address!("4e62068525ab11fe768e29dfd00ef909b9803016")
        );
        assert_eq!(hops[2].token_out, t.token);
        assert_eq!(hops[2].tick_spacing, 200);
        assert_eq!(
            hops[2].hooks,
            address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044")
        );
        let call = executeCall::abi_decode_raw(&f.input[4..], false).unwrap();
        assert_eq!(call.commands.as_ref(), &[0x05, 0x22, 0x00, 0x00, 0x19]);
        let v4 = call.inputs[4].as_ref();
        let min = U256::from_be_slice(&v4[5 * 32..6 * 32]);
        assert_eq!(t.amount_out_min, min);
        AxiomVenue
            .encode_buy(
                &t,
                U256::from(6_000_000_000_000_000u128),
                U256::from(1),
                &ctx(),
            )
            .expect("encode mixed v3+v4");
    }

    #[test]
    fn axiom_v4_meme_meme_without_prev_is_no_pool() {
        let full = axiom_tx_on(
            AXIOM_ROUTER_2,
            include_bytes!("../testdata/axiom_c255_0522000019.bin"),
            101_000_000_000_000_000,
        );
        let call = executeCall::abi_decode_raw(&full.input[4..], false).unwrap();
        assert_eq!(call.commands.as_ref()[4], 0x19);
        let solo = executeCall {
            commands: Bytes::from(vec![0x19]),
            inputs: vec![call.inputs[4].clone()],
            deadline: call.deadline,
        };
        let mut input = AXIOM_EXECUTE.to_vec();
        solo.abi_encode_raw(&mut input);
        let f = FeedTx {
            tx_hash: B256::repeat_byte(0x40),
            from: address!("7f08779b038a081ededc171a6401d54c7db41ee5"),
            to: AXIOM_ROUTER_2,
            value: U256::from(101_000_000_000_000_000u128),
            input: Bytes::from(input),
        };
        assert!(matches!(
            AxiomVenue.decode(&f, &WarmIndex::default()),
            Decoded::None
        ));
        assert_eq!(
            AxiomVenue.unadapted(&f),
            Some(UnadaptedReason::NoPoolInCalldata)
        );
    }

    #[test]
    fn axiom_v3_buy_is_exact_and_encodes() {
        let f = axiom_tx(
            include_bytes!("../testdata/axiom_40e56_v3_buy.bin"),
            41_812_159_513_897_070,
        );
        let Decoded::Exact(t) = AxiomVenue.decode(&f, &WarmIndex::default()) else {
            panic!(
                "expected Exact, got {:?}",
                AxiomVenue.decode(&f, &WarmIndex::default())
            );
        };
        assert!(!t.is_sell);
        assert_eq!(t.venue, VenueId::Axiom);
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        assert!(!hops.is_empty());
        assert_eq!(hops[0].command_type, 1);
        assert_eq!(hops[0].token_in, crate::types::WETH);
        assert_eq!(
            hops[0].fee, 10_000,
            "fee is in the packed path, not invented"
        );
        assert_eq!(
            hops[0].payer,
            crate::create2::v3_pool(hops[0].token_in, hops[0].token_out, hops[0].fee)
        );
        AxiomVenue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .expect("encode");
    }

    #[test]
    fn axiom_encode_sell_reverses_our_buy_hops() {
        let f = axiom_tx(
            include_bytes!("../testdata/axiom_40e56_buy.bin"),
            97_932_079_550_000_000,
        );
        let Decoded::Exact(t) = AxiomVenue.decode(&f, &WarmIndex::default()) else {
            panic!();
        };
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        let p = Position {
            token: t.token,
            amount: U256::from(10),
            funding_asset: hops[0].token_in,
            route: t.route.clone(),
            venue: VenueId::Axiom,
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
        };
        AxiomVenue
            .encode_sell(&p, U256::from(1), U256::from(1), &ctx())
            .expect("reverse buy");
    }

    #[test]
    fn axiom_command_bytes_on_40e56_tape_are_classified() {
        use crate::replay::load_replay_text;
        use std::collections::BTreeSet;
        use std::path::Path;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/leader_40e56_30d.jsonl");
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let txs = load_replay_text(&text).unwrap();
        let mut unseen = BTreeSet::new();
        for tx in &txs {
            let feed = FeedTx {
                tx_hash: tx.tx_hash,
                from: tx.from,
                to: tx.to.unwrap_or_default(),
                value: tx.value,
                input: tx.input.clone(),
            };
            if feed.selector() != AXIOM_EXECUTE || feed.to != AXIOM_ROUTER {
                continue;
            }
            let call = executeCall::abi_decode_raw(&feed.input[4..], false).unwrap();
            for (i, cmd) in call.commands.iter().copied().enumerate() {
                let input = call.inputs.get(i).map(|b| b.as_ref()).unwrap_or(&[]);
                if classify_cmd(cmd, input).is_none() {
                    unseen.insert(cmd);
                }
            }
        }
        assert!(unseen.is_empty(), "unclassified Axiom cmds {unseen:?}");
    }

    #[test]
    fn axiom_has_no_scan_and_no_invented_fee() {
        let src = include_str!("axiom.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        assert!(!src.contains(concat!("scan_", "addrs")));
        assert!(!src.contains("10_000"));
        assert!(!src.contains("10000"));
    }

    fn axiom_tx_with_command_seq(seq: &str) -> Option<FeedTx> {
        use crate::replay::load_replay_text;
        use std::path::Path;
        let text = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/leader_40e56_30d.jsonl"),
        )
        .ok()?;
        for tx in load_replay_text(&text).ok()? {
            let feed = FeedTx {
                tx_hash: tx.tx_hash,
                from: tx.from,
                to: tx.to.unwrap_or_default(),
                value: tx.value,
                input: tx.input.clone(),
            };
            if feed.selector() != AXIOM_EXECUTE || feed.to != AXIOM_ROUTER {
                continue;
            }
            let call = executeCall::abi_decode_raw(&feed.input[4..], false).ok()?;
            let cmd_hex: String = call.commands.iter().map(|c| format!("{c:02x}")).collect();
            if cmd_hex == seq {
                return Some(feed);
            }
        }
        None
    }

    #[test]
    fn axiom_cmd_10_junk_path_does_not_exact_buy_garbage_token() {
        use crate::replay::load_replay_text;
        use std::path::Path;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/leader_40e56_30d.jsonl");
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let txs = load_replay_text(&text).unwrap();
        let garbage = address!("0000000000000000800000000000000000000000");
        let mut saw_cmd_10 = false;
        for tx in &txs {
            let feed = FeedTx {
                tx_hash: tx.tx_hash,
                from: tx.from,
                to: tx.to.unwrap_or_default(),
                value: tx.value,
                input: tx.input.clone(),
            };
            if feed.selector() != AXIOM_EXECUTE || feed.to != AXIOM_ROUTER {
                continue;
            }
            let call = executeCall::abi_decode_raw(&feed.input[4..], false).unwrap();
            if !call.commands.iter().any(|&c| c == CMD_10) {
                continue;
            }
            saw_cmd_10 = true;
            let rows = AxiomVenue.decode_all(&feed, &WarmIndex::default());
            assert!(
                !rows
                    .iter()
                    .any(|r| matches!(r, Decoded::Exact(t) if t.token == garbage)),
                "0x10 junk path must not Exact-buy garbage token on {}",
                feed.tx_hash
            );
        }
        assert!(saw_cmd_10, "tape must contain 0x10 commands");
    }

    #[test]
    fn axiom_cmd_08_tokens_without_pool_fail_closes_with_sibling_hop() {
        let Some(f) = axiom_tx_with_command_seq("05220008") else {
            return;
        };
        assert!(matches!(
            AxiomVenue.decode_all(&f, &WarmIndex::default()).as_slice(),
            [Decoded::None]
        ));
        assert_eq!(
            AxiomVenue.unadapted(&f),
            Some(UnadaptedReason::NoPoolInCalldata)
        );
    }

    #[test]
    fn axiom_cmd_10_tokens_without_pool_fail_closes_with_sibling_hop() {
        let Some(f) = axiom_tx_with_command_seq("0522001019") else {
            return;
        };
        assert!(matches!(
            AxiomVenue.decode_all(&f, &WarmIndex::default()).as_slice(),
            [Decoded::None]
        ));
        assert_eq!(
            AxiomVenue.unadapted(&f),
            Some(UnadaptedReason::NoPoolInCalldata)
        );
    }

    #[test]
    fn axiom_7f08_v4_19_on_second_router_is_exact() {
        let f = axiom_tx_on(
            AXIOM_ROUTER_2,
            include_bytes!("../testdata/axiom_7f08_v4_19.bin"),
            32_253_058_224_000_000,
        );
        assert!(AxiomVenue.claims(f.to, f.selector(), &WarmIndex::default()));
        let Decoded::Exact(t) = AxiomVenue.decode(&f, &WarmIndex::default()) else {
            panic!(
                "expected Exact, got {:?}",
                AxiomVenue.decode(&f, &WarmIndex::default())
            );
        };
        assert!(!t.is_sell);
        assert_eq!(
            t.token,
            address!("16a36fb5398b0ed208119472eeffd1c68e59774a")
        );
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        assert_eq!(hops[0].command_type, 2);
        assert_eq!(hops[0].tick_spacing, 200);
        assert_eq!(
            hops[0].hooks,
            address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044")
        );
        AxiomVenue
            .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
            .expect("encode");
    }

    #[test]
    fn axiom_7f08_v4_19_dynfee_is_exact() {
        let f = axiom_tx_on(
            AXIOM_ROUTER_2,
            include_bytes!("../testdata/axiom_7f08_v4_19_dynfee.bin"),
            32_307_599_999_999_999,
        );
        let Decoded::Exact(t) = AxiomVenue.decode(&f, &WarmIndex::default()) else {
            panic!(
                "expected Exact, got {:?} unadapted={:?}",
                AxiomVenue.decode(&f, &WarmIndex::default()),
                AxiomVenue.unadapted(&f)
            );
        };
        assert_eq!(
            t.token,
            address!("fb940173eb603477c2c105b0fb809baa9c981e18")
        );
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        assert_eq!(hops[0].command_type, 2);
        assert!(hops[0].token_in.is_zero());
        assert_eq!(hops[0].tick_spacing, 8);
        assert_eq!(
            hops[0].hooks,
            address!("4e3468951d49f2eea976ed0d6e75ffcb44a9a544")
        );
    }

    #[test]
    fn axiom_7f08_v4_1a_native_is_sell() {
        let f = axiom_tx_on(
            AXIOM_ROUTER_2,
            include_bytes!("../testdata/axiom_7f08_v4_1a.bin"),
            100_000_000_000_000,
        );
        let Decoded::Exact(t) = AxiomVenue.decode(&f, &WarmIndex::default()) else {
            panic!(
                "expected Exact sell, got {:?} unadapted={:?}",
                AxiomVenue.decode(&f, &WarmIndex::default()),
                AxiomVenue.unadapted(&f)
            );
        };
        assert!(t.is_sell, "0x1a is the V4 sell, not a tip-sized buy");
        assert_eq!(
            t.token,
            address!("89eac0b73cf6955fe4f22270e8f48d6f5c159804")
        );
        assert_eq!(
            t.amount_in,
            U256::from_str_radix("163d0f9048dc949544eca", 16).unwrap(),
            "w5 tokensIn, not tx.value (the 0x05 tip)"
        );
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        assert_eq!(hops[0].command_type, 2);
        assert_eq!(hops[0].token_in, t.token);
        assert!(hops[0].token_out.is_zero());
        assert_eq!(hops[0].tick_spacing, 200);
        assert_eq!(
            hops[0].hooks,
            address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044")
        );
        assert!(
            AxiomVenue
                .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
                .is_err(),
            "a sell must not encode as a buy"
        );
    }

    #[test]
    fn axiom_7f08_v4_1a_weth_is_sell() {
        let f = axiom_tx_on(
            AXIOM_ROUTER_2,
            include_bytes!("../testdata/axiom_7f08_v4_1a_weth.bin"),
            1_000_000_000_000_000,
        );
        let Decoded::Exact(t) = AxiomVenue.decode(&f, &WarmIndex::default()) else {
            panic!(
                "expected Exact sell, got {:?} unadapted={:?}",
                AxiomVenue.decode(&f, &WarmIndex::default()),
                AxiomVenue.unadapted(&f)
            );
        };
        assert!(t.is_sell);
        assert_eq!(
            t.token,
            address!("6a828e4c2b5a0648de3039ceb793dae12863fdad")
        );
        assert_eq!(
            t.amount_in,
            U256::from_str_radix("1150f6b755275073a93", 16).unwrap()
        );
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        assert_eq!(hops[0].command_type, 2);
        assert_eq!(hops[0].token_in, t.token);
        assert_eq!(hops[0].token_out, crate::types::WETH);
        assert_eq!(hops[0].tick_spacing, 8);
        assert_eq!(
            hops[0].hooks,
            address!("4e3468951d49f2eea976ed0d6e75ffcb44a9a544")
        );
    }

    #[test]
    fn axiom_buy_requires_value_above_the_05_tip() {
        let f = axiom_tx_on(
            AXIOM_ROUTER_2,
            include_bytes!("../testdata/axiom_7f08_v4_19.bin"),
            1_000_000_000_000_000,
        );
        assert!(matches!(
            AxiomVenue.decode_all(&f, &WarmIndex::default()).as_slice(),
            [Decoded::None]
        ));
        assert_eq!(
            AxiomVenue.unadapted(&f),
            Some(UnadaptedReason::TokenMismatch)
        );
    }

    #[test]
    fn axiom_7f08_37_is_curve_hop_b1_when_caps_off() {
        let f = axiom_tx_on(
            AXIOM_ROUTER_2,
            include_bytes!("../testdata/axiom_7f08_37.bin"),
            77_894_669_200_000_000,
        );
        assert!(matches!(
            AxiomVenue.decode_all(&f, &WarmIndex::default()).as_slice(),
            [Decoded::None]
        ));
        assert_eq!(AxiomVenue.unadapted(&f), Some(UnadaptedReason::CurveHopB1));
    }

    #[test]
    fn axiom_7f08_37_is_kind3_and_encodes_under_caps() {
        let f = axiom_tx_on(
            AXIOM_ROUTER_2,
            include_bytes!("../testdata/axiom_7f08_37.bin"),
            77_894_669_200_000_000,
        );
        with_caps(
            SwapperCaps {
                pons_curve: true,
                resolve: false,
            },
            || {
                let Decoded::Exact(t) = AxiomVenue.decode(&f, &WarmIndex::default()) else {
                    panic!(
                        "expected Exact, got {:?} unadapted={:?}",
                        AxiomVenue.decode(&f, &WarmIndex::default()),
                        AxiomVenue.unadapted(&f)
                    );
                };
                assert!(!t.is_sell);
                assert_eq!(
                    t.token,
                    address!("7c15fd5cec8eff7493787200d6bb44920c0e2fcd")
                );
                assert_eq!(t.amount_in, U256::from(76_894_669_200_000_000u128));
                assert_eq!(
                    t.amount_out_min,
                    U256::from_str_radix("0da55ea8742b0519b45881", 16).unwrap()
                );
                let Route::Uniswap(hops) = &t.route else {
                    panic!()
                };
                assert_eq!(hops.len(), 1);
                assert_eq!(hops[0].command_type, 3);
                assert!(hops[0].token_in.is_zero());
                assert_eq!(hops[0].token_out, t.token);
                let call = AxiomVenue
                    .encode_buy(&t, U256::from(7), U256::from(1), &ctx())
                    .expect("encode");
                assert_eq!(call.to, ctx().swapper);
                assert!(call.value.is_zero());
                let p = Position {
                    token: t.token,
                    amount: U256::from(9),
                    funding_asset: Address::ZERO,
                    route: t.route.clone(),
                    venue: VenueId::Axiom,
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
                };
                let sell = AxiomVenue
                    .encode_sell(&p, U256::from(9), U256::from(1), &ctx())
                    .expect("reverse kind-3 sell");
                assert_eq!(sell.to, ctx().swapper);
                assert!(sell.value.is_zero());
            },
        );
    }

    fn assert_curve_sell(f: &FeedTx, token: Address, tokens_in: &str, min_out: &str) {
        let Decoded::Exact(t) = AxiomVenue.decode(f, &WarmIndex::default()) else {
            panic!(
                "expected Exact curve sell, got {:?} unadapted={:?}",
                AxiomVenue.decode(f, &WarmIndex::default()),
                AxiomVenue.unadapted(f)
            );
        };
        assert!(t.is_sell, "0x38 is the curve sell");
        assert_eq!(t.venue, VenueId::Axiom);
        assert_eq!(t.token, token, "0x38 w0 is the meme");
        assert_eq!(
            t.amount_in,
            U256::from_str_radix(tokens_in, 16).unwrap(),
            "0x38 w1 is tokensIn (pinned to the Transfer amount on fa3e33's receipt)"
        );
        assert_eq!(t.amount_out_min, U256::from_str_radix(min_out, 16).unwrap());
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        assert_eq!(hops.len(), 1);
        assert_eq!(hops[0].command_type, 3);
        assert_eq!(hops[0].token_in, token);
        assert!(hops[0].token_out.is_zero());
        assert_eq!(AxiomVenue.unadapted(f), None);
        assert!(
            AxiomVenue
                .encode_buy(&t, U256::from(1), U256::from(1), &ctx())
                .is_err(),
            "a sell must not encode as a buy"
        );
    }

    #[test]
    fn axiom_7f08_38_is_exact_curve_sell_regardless_of_caps() {
        let f = axiom_tx_on(
            AXIOM_ROUTER_2,
            include_bytes!("../testdata/axiom_7f08_38.bin"),
            100_000_000_000_000,
        );
        assert!(AxiomVenue.claims(f.to, f.selector(), &WarmIndex::default()));
        assert_curve_sell(
            &f,
            address!("6239294e2a4515a53285a06e6f6bbd4a114f7268"),
            "49437602ab07c273b4e42",
            "0",
        );
        with_caps(
            SwapperCaps {
                pons_curve: true,
                resolve: false,
            },
            || {
                assert_curve_sell(
                    &f,
                    address!("6239294e2a4515a53285a06e6f6bbd4a114f7268"),
                    "49437602ab07c273b4e42",
                    "0",
                );
            },
        );
    }

    #[test]
    fn axiom_7f08_fa3e33_is_exact_curve_sell() {
        // Live row 2026-09-10 (`Skip(KnownUnadapted)` / `no_pool_in_calldata`).
        // Receipt: Transfer of 0x6c15ae727925a14ea669 from the leader, CurveSell
        // on 0x7bd3…1c33, router tip event 0x5af3107a4000 == tx.value.
        let f = axiom_tx_on(
            AXIOM_ROUTER_2,
            include_bytes!("../testdata/axiom_7f08_fa3e33.bin"),
            100_000_000_000_000,
        );
        assert_curve_sell(
            &f,
            address!("5c25516487daf97a8d337914b9680954c2f633ca"),
            "6c15ae727925a14ea669",
            "0",
        );
    }

    #[test]
    fn axiom_commands_include_sell_by_opcode_not_value() {
        let sells: &[&[u8]] = &[
            include_bytes!("../testdata/axiom_7f08_38.bin"),
            include_bytes!("../testdata/axiom_7f08_fa3e33.bin"),
            include_bytes!("../testdata/axiom_7f08_v4_1a.bin"),
            include_bytes!("../testdata/axiom_7f08_v4_1a_weth.bin"),
        ];
        for bin in sells {
            assert_eq!(
                commands_include_sell(bin),
                Some(true),
                "{}",
                hex::encode(&bin[..4])
            );
        }
        let buys: &[&[u8]] = &[
            include_bytes!("../testdata/axiom_7f08_v4_19.bin"),
            include_bytes!("../testdata/axiom_7f08_v4_19_dynfee.bin"),
            include_bytes!("../testdata/axiom_7f08_37.bin"),
            include_bytes!("../testdata/axiom_40e56_buy.bin"),
            include_bytes!("../testdata/axiom_40e56_v3_buy.bin"),
            include_bytes!("../testdata/axiom_40e56_nocol.bin"),
        ];
        for bin in buys {
            assert_eq!(commands_include_sell(bin), Some(false));
        }
        assert_eq!(commands_include_sell(&[0x3e, 0x0f, 0x9c, 0x3c, 0, 0]), None);
        assert_eq!(commands_include_sell(&[0x3e, 0x0f]), None);
    }

    #[test]
    fn axiom_claims_only_router_and_selector() {
        let idx = WarmIndex::default();
        let v = AxiomVenue;
        assert!(v.claims(AXIOM_ROUTER, AXIOM_EXECUTE, &idx));
        assert!(v.claims(AXIOM_ROUTER_2, AXIOM_EXECUTE, &idx));
        assert!(!v.claims(
            address!("8876789976decbfcbbbe364623c63652db8c0904"),
            AXIOM_EXECUTE,
            &idx
        ));
        assert!(!v.claims(AXIOM_ROUTER, UR_EXECUTE, &idx));
        let ur = feed(UR_ROUTER, UR_EXECUTE);
        assert_eq!(
            crate::classify::classify(ur.to, ur.selector(), &idx, &default_venues().as_slice())
                .map(|x| x.id()),
            Some(VenueId::Ur)
        );
        let ax = feed(AXIOM_ROUTER, AXIOM_EXECUTE);
        assert_eq!(
            crate::classify::classify(ax.to, ax.selector(), &idx, &default_venues().as_slice())
                .map(|x| x.id()),
            Some(VenueId::Axiom)
        );
    }
}
