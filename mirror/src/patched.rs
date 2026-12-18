//! PatchedCopy: rewrite a leader native buy to our size. Pure. No RPC.
use crate::axiom::{commands_include_sell, AXIOM_EXECUTE, AXIOM_ROUTER, AXIOM_ROUTER_2};
use crate::create2::{V2_FACTORY, V3_FACTORY, V3_FACTORY_C062, V3_FACTORY_E519};
use crate::e492::E492_ROUTER;
use crate::encode::{caps, encode_resolve};
use crate::gmgn::GMGN_ROUTER;
use crate::index::WarmIndex;
use crate::instant::{CAF681, SWAP_ROUTER_56B2};
use crate::pons::PONS_LAB;
use crate::sigma_grammar::{SIGMA_FEE_SINK, SIGMA_SEL};
use crate::types::{
    is_funding_asset, plausible_meme, Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, Position,
    VenueId, POOL_MANAGER, USDG, WETH,
};
use crate::ur::{UR_EXECUTE, UR_ROUTER, UR_ROUTER_2};
use crate::venue::Venue;
use alloy::primitives::{address, Address, Bytes, U256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use std::collections::HashSet;

sol! {
    function execute(bytes commands, bytes[] inputs, uint256 deadline) external payable;
}

const CMD_FEE: u8 = 0x05;
const CMD_SWEEP: u8 = 0x04;
const CMD_SKIP_23: u8 = 0x23;
const CMD_SKIP_24: u8 = 0x24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchSkip {
    Erc20Quoted,
    LeaderAddrPacked,
    ToIsOurs,
    CalldataTooShort,
    NotABuy,
    AxiomForward,
}

impl PatchSkip {
    pub fn label(self) -> &'static str {
        match self {
            Self::Erc20Quoted => "erc20_quoted",
            Self::LeaderAddrPacked => "leader_addr_packed",
            Self::ToIsOurs => "to_is_ours",
            Self::CalldataTooShort => "calldata_too_short",
            Self::NotABuy => "not_a_buy",
            Self::AxiomForward => "axiom_forward",
        }
    }
}

/// Why `detect::try_patched_copy` did not stamp a Patched `WouldFire`. Taped
/// as `patched_skip` on rostered `Decoded::None` rows so a `KnownUnadapted`
/// row says whether PatchedCopy refused (and why) or never applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchedSkip {
    /// Exact/Partial decoded; PatchedCopy is never consulted.
    Decoded,
    NotRoster,
    Paused,
    Catchup,
    /// Per-leader `patched_copy: false`.
    OptOut,
    ValueZero,
    /// Native `feed.value` below per-leader `min_leader_wei`. `value == 0` stays ValueZero.
    Dust,
    /// No WETH size / match cap on the roster row.
    NoWethSize,
    Rewrite(PatchSkip),
}

impl PatchedSkip {
    pub fn label(self) -> &'static str {
        match self {
            Self::Decoded => "decoded",
            Self::NotRoster => "not_roster",
            Self::Paused => "paused",
            Self::Catchup => "catchup",
            Self::OptOut => "opt_out",
            Self::ValueZero => "value_zero",
            Self::Dust => "dust",
            Self::NoWethSize => "no_weth_size",
            Self::Rewrite(r) => r.label(),
        }
    }

    /// Worth a tape field: the leader is rostered and nothing decoded.
    pub fn taped(self) -> Option<&'static str> {
        match self {
            Self::Decoded | Self::NotRoster => None,
            other => Some(other.label()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    ValueWord,
    ValuePacked,
    Recipient,
    Verbatim,
    MinOutZeroed(usize),
    AxiomTipZero,
}

#[derive(Debug, Clone)]
pub struct Rewritten {
    pub inner: Call,
    pub rules: Vec<Rule>,
    pub size_clamped: Option<U256>,
    pub candidates: Vec<Address>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PatchTable {
    pub entries: Vec<PatchEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatchEntry {
    pub to: Option<Address>,
    pub selector: [u8; 4],
    pub min_out_word: usize,
}

impl PatchTable {
    pub fn min_out_word(&self, to: Address, selector: [u8; 4]) -> Option<usize> {
        self.entries.iter().find_map(|e| {
            if e.selector != selector {
                return None;
            }
            match e.to {
                None => Some(e.min_out_word),
                Some(t) if t == to => Some(e.min_out_word),
                _ => None,
            }
        })
    }
}

pub fn x39_min_out() -> PatchTable {
    PatchTable {
        entries: vec![PatchEntry {
            to: None,
            selector: [0x39, 0xec, 0xce, 0x49],
            min_out_word: 1,
        }],
    }
}

fn zero_min_out_word(data: &mut [u8], word: usize) -> bool {
    let off = 4 + word * 32;
    let Some(slot) = data.get_mut(off..off + 32) else {
        return false;
    };
    slot.fill(0);
    true
}

fn be_trimmed(v: U256) -> Vec<u8> {
    let b = v.to_be_bytes::<32>();
    match b.iter().position(|&x| x != 0) {
        Some(i) => b[i..].to_vec(),
        None => vec![0],
    }
}

fn be_width(v: U256, width: usize) -> Option<[u8; 32]> {
    let b = v.to_be_bytes::<32>();
    if width == 0 || width > 32 {
        return None;
    }
    if b[..32 - width].iter().any(|&x| x != 0) {
        return None;
    }
    Some(b)
}

fn replace_abi_words(data: &mut [u8], old: &U256, new: &U256) -> usize {
    let old_b = old.to_be_bytes::<32>();
    let new_b = new.to_be_bytes::<32>();
    let mut hits = 0;
    let mut i = 4;
    while i + 32 <= data.len() {
        if data[i..i + 32] == old_b {
            data[i..i + 32].copy_from_slice(&new_b);
            hits += 1;
        }
        i += 32;
    }
    hits
}

fn replace_packed(data: &mut [u8], needle: &[u8], repl: &[u8]) -> usize {
    if needle.len() < 4 || needle.len() != repl.len() {
        return 0;
    }
    let mut hits = 0;
    let mut i = 4;
    while i + needle.len() <= data.len() {
        if &data[i..i + needle.len()] == needle {
            data[i..i + needle.len()].copy_from_slice(repl);
            hits += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    hits
}

fn pad32(addr: Address) -> [u8; 32] {
    let mut w = [0u8; 32];
    w[12..].copy_from_slice(addr.as_slice());
    w
}

fn abi_addr_offset(i: usize) -> bool {
    i >= 16 && (i - 16) % 32 == 0
}

fn leader_addr_packed(data: &[u8], from: Address) -> bool {
    if from.is_zero() {
        return false;
    }
    let needle = from.as_slice();
    let mut i = 0;
    while i + 20 <= data.len() {
        if &data[i..i + 20] == needle && !abi_addr_offset(i) {
            return true;
        }
        i += 1;
    }
    false
}

fn replace_recipient(data: &mut [u8], from: Address, swapper: Address) -> usize {
    let old = pad32(from);
    let new = pad32(swapper);
    let mut hits = 0;
    let mut i = 4;
    while i + 32 <= data.len() {
        if data[i..i + 32] == old {
            data[i..i + 32].copy_from_slice(&new);
            hits += 1;
        }
        i += 32;
    }
    hits
}

fn is_axiom_execute(to: Address, selector: [u8; 4]) -> bool {
    selector == AXIOM_EXECUTE && (to == AXIOM_ROUTER || to == AXIOM_ROUTER_2)
}

fn word_u256(input: &[u8], i: usize) -> Option<U256> {
    let off = i * 32;
    Some(U256::from_be_slice(input.get(off..off + 32)?))
}

fn axiom_fee_tips(input: &[u8]) -> Option<Vec<U256>> {
    if input.len() < 4 {
        return None;
    }
    let call = executeCall::abi_decode_raw(&input[4..], false).ok()?;
    let mut tips = Vec::new();
    for (i, cmd) in call.commands.iter().copied().enumerate() {
        if cmd != CMD_FEE {
            continue;
        }
        let Some(blob) = call.inputs.get(i) else {
            continue;
        };
        if let Some(tip) = word_u256(blob.as_ref(), 2) {
            tips.push(tip);
        }
    }
    Some(tips)
}

/// Axiom `execute` is a buy only when (a) no sell opcode is present and (b) the
/// leader funds something beyond the `0x05` tips. (a) comes from the command
/// bytes (`axiom::commands_include_sell`), so a sell that carries ETH above the
/// tip is still refused; (b) alone let `05382304` + 1 wei through. Sells the
/// UI attaches exactly the tip to fail both.
fn axiom_not_a_buy(tx: &FeedTx) -> bool {
    let input = tx.input.as_ref();
    if commands_include_sell(input) == Some(true) {
        return true;
    }
    axiom_fee_tips(input)
        .map(|tips| {
            tips.iter()
                .fold(U256::ZERO, |acc, t| acc.saturating_add(*t))
                >= tx.value
        })
        .unwrap_or(false)
}

fn zero_axiom_tips(calldata: &mut Vec<u8>) -> bool {
    if calldata.len() < 4 || calldata[..4] != AXIOM_EXECUTE {
        return false;
    }
    let Some(tips) = axiom_fee_tips(calldata) else {
        return false;
    };
    let mut saw = false;
    for tip in tips {
        if tip.is_zero() {
            continue;
        }
        if replace_abi_words(calldata, &tip, &U256::ZERO) > 0 {
            saw = true;
        }
    }
    saw
}

pub fn rewrite(
    tx: &FeedTx,
    swapper: Address,
    size: U256,
    table: &PatchTable,
) -> Result<Rewritten, PatchSkip> {
    if tx.value.is_zero() {
        return Err(PatchSkip::Erc20Quoted);
    }
    if tx.input.len() < 4 {
        return Err(PatchSkip::CalldataTooShort);
    }
    if tx.to == swapper || tx.to == WETH || tx.to == USDG {
        return Err(PatchSkip::ToIsOurs);
    }
    if is_axiom_execute(tx.to, tx.selector()) && axiom_not_a_buy(tx) {
        return Err(PatchSkip::NotABuy);
    }
    if is_axiom_execute(tx.to, tx.selector()) {
        return Err(PatchSkip::AxiomForward);
    }

    let mut calldata = tx.input.to_vec();
    let mut rules = Vec::new();

    if replace_abi_words(&mut calldata, &tx.value, &size) > 0 {
        rules.push(Rule::ValueWord);
    }

    let needle = be_trimmed(tx.value);
    if let Some(wide) = be_width(size, needle.len()) {
        let repl = &wide[32 - needle.len()..];
        if replace_packed(&mut calldata, &needle, repl) > 0 {
            rules.push(Rule::ValuePacked);
        }
    }

    if leader_addr_packed(&calldata, tx.from) {
        return Err(PatchSkip::LeaderAddrPacked);
    }
    if replace_recipient(&mut calldata, tx.from, swapper) > 0 {
        rules.push(Rule::Recipient);
    }

    if is_axiom_execute(tx.to, tx.selector()) && zero_axiom_tips(&mut calldata) {
        rules.push(Rule::AxiomTipZero);
    }

    let value_hit = rules
        .iter()
        .any(|r| matches!(r, Rule::ValueWord | Rule::ValuePacked));
    if !value_hit {
        rules.push(Rule::Verbatim);
    }

    if let Some(k) = table.min_out_word(tx.to, tx.selector()) {
        if zero_min_out_word(&mut calldata, k) {
            rules.push(Rule::MinOutZeroed(k));
        }
    }

    debug_assert_eq!(
        &calldata[..4],
        &tx.input[..4],
        "rewrite must keep the leader selector"
    );

    Ok(Rewritten {
        inner: Call {
            to: tx.to,
            value: size,
            calldata,
        },
        rules,
        size_clamped: None,
        candidates: candidates(tx, swapper),
    })
}

fn is_infra(a: Address) -> bool {
    a == POOL_MANAGER
        || a == WETH
        || a == USDG
        || a == AXIOM_ROUTER
        || a == AXIOM_ROUTER_2
        || a == GMGN_ROUTER
        || a == E492_ROUTER
        || a == UR_ROUTER
        || a == UR_ROUTER_2
        || a == CAF681
        || a == SWAP_ROUTER_56B2
        || a == PONS_LAB
        || a == SIGMA_FEE_SINK
        || a == V3_FACTORY
        || a == V3_FACTORY_E519
        || a == V3_FACTORY_C062
        || a == V2_FACTORY
        || a == address!("7eD598BcEf8bd9Edd8C97A195C6d13f40801EC7e")
        || a == address!("569319680e2f921a23340d9a223c48f7b07c55bd")
        || a == address!("3711cEa4fEAdE896c913c68F01eDa97cB06d1A42")
        // V4 meme hooks: never the bought token. Packed resolve would probe them.
        || a == address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044")
        || a == address!("4e3468951d49f2eea976ed0d6e75ffcb44a9a544")
        || a == address!("6fb4460e4bebf662fcd9bfa5ce6d6231732bb86c")
}

/// Addresses that could be the bought meme. Packed byte-slides are banned:
/// a plausible-looking ghost skips 20 bytes and misses the real token, and
/// `executeResolve` then reverts `NoBalance` while the bag sits on the swapper.
///
/// Sigma: grammar header `addrs` (works on leftover op tails).
/// Axiom/UR `execute`: command input blobs (V3 path, V4 currencies, ABI words).
/// Anything else: ABI-aligned 12-zero words only.
fn candidates(tx: &FeedTx, swapper: Address) -> Vec<Address> {
    let blob = tx.input.as_ref();
    if blob.len() < 24 {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let keep = |a: Address| {
        a != tx.to
            && a != tx.from
            && a != swapper
            && !is_funding_asset(a)
            && !is_infra(a)
            && plausible_meme(a)
    };
    let push = |a: Address, seen: &mut HashSet<Address>, out: &mut Vec<Address>| {
        if keep(a) && seen.insert(a) {
            out.push(a);
        }
    };
    if blob[..4] == SIGMA_SEL {
        for a in crate::sigma_grammar::header_addrs(blob) {
            push(a, &mut seen, &mut out);
        }
        return out;
    }
    if is_abi_execute(blob) {
        if let Some(addrs) = execute_memes(blob) {
            for a in addrs {
                push(a, &mut seen, &mut out);
            }
            return out;
        }
    }
    let mut i = 4;
    while i + 32 <= blob.len() {
        if blob[i..i + 12].iter().all(|b| *b == 0) {
            let a = Address::from_slice(&blob[i + 12..i + 32]);
            push(a, &mut seen, &mut out);
        }
        i += 32;
    }
    out
}

fn is_abi_execute(blob: &[u8]) -> bool {
    blob.len() >= 4 && (blob[..4] == AXIOM_EXECUTE || blob[..4] == UR_EXECUTE)
}

fn execute_memes(input: &[u8]) -> Option<Vec<Address>> {
    let call = executeCall::abi_decode_raw(&input[4..], false).ok()?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (i, cmd) in call.commands.iter().copied().enumerate() {
        if matches!(cmd, CMD_SWEEP | CMD_FEE | CMD_SKIP_23 | CMD_SKIP_24) {
            continue;
        }
        let Some(blob) = call.inputs.get(i) else {
            continue;
        };
        if cmd == 0x22 && v3_tokens_in_cmd(blob.as_ref()).is_none() {
            continue;
        }
        for a in addrs_in_command_blob(blob.as_ref()) {
            if !a.is_zero() && seen.insert(a) {
                out.push(a);
            }
        }
    }
    Some(out)
}

fn addrs_in_command_blob(blob: &[u8]) -> Vec<Address> {
    if let Some(tokens) = v3_tokens_in_cmd(blob) {
        return tokens;
    }
    if let Some(pair) = v4_currency_addrs(blob) {
        return pair;
    }
    let skip = abi_address_array_set(blob);
    let mut out = Vec::new();
    let mut i = 0;
    while i + 32 <= blob.len() {
        if blob[i..i + 12].iter().all(|b| *b == 0) {
            let a = Address::from_slice(&blob[i + 12..i + 32]);
            if !a.is_zero() && !skip.contains(&a) {
                out.push(a);
            }
        }
        i += 32;
    }
    out
}

fn word_addr(input: &[u8], i: usize) -> Option<Address> {
    let off = i * 32;
    let w = input.get(off..off + 32)?;
    Some(Address::from_slice(&w[12..32]))
}

fn word_is_abi_addr(input: &[u8], i: usize) -> bool {
    let off = i * 32;
    input
        .get(off..off + 12)
        .is_some_and(|p| p.iter().all(|b| *b == 0))
}

fn v4_currency_addrs(blob: &[u8]) -> Option<Vec<Address>> {
    if !word_is_abi_addr(blob, 0) || !word_is_abi_addr(blob, 1) {
        return None;
    }
    let c0 = word_addr(blob, 0)?;
    let c1 = word_addr(blob, 1)?;
    if c0 == c1 {
        return None;
    }
    if is_funding_asset(c0) == is_funding_asset(c1) {
        return None;
    }
    let tick = word_u256(blob, 3)?;
    let tick_i = i32::try_from(tick).ok()?;
    if tick_i <= 0 {
        return None;
    }
    Some(vec![c0, c1])
}

fn packed_v3_path_tokens(path: &[u8]) -> Option<Vec<Address>> {
    if path.len() < 43 {
        return None;
    }
    // Trailing bytes after a valid `20 + 23*n` prefix are common (Axiom 0x00).
    let max_legs = (path.len().saturating_sub(20)) / 23;
    for legs in (1..=max_legs).rev() {
        let len = 20 + 23 * legs;
        let slice = &path[..len];
        if (slice.len() - 20) % 23 != 0 {
            continue;
        }
        let mut out = vec![Address::from_slice(&slice[..20])];
        let mut i = 20;
        while i + 23 <= slice.len() {
            out.push(Address::from_slice(&slice[i + 3..i + 23]));
            i += 23;
        }
        return Some(out);
    }
    None
}

fn dyn_bytes_at(input: &[u8], rel: usize) -> Option<&[u8]> {
    if rel % 32 != 0 || rel + 32 > input.len() {
        return None;
    }
    let len = word_u256(input, rel / 32)?;
    if len.bit_len() > usize::BITS as usize {
        return None;
    }
    let n = len.to::<usize>();
    input.get(rel + 32..rel + 32 + n)
}

fn word_is_small_offset(input: &[u8], i: usize) -> bool {
    let Some(v) = word_u256(input, i) else {
        return false;
    };
    if v.bit_len() > usize::BITS as usize {
        return false;
    }
    let n = v.to::<usize>();
    n >= 32 && n % 32 == 0 && n < input.len() && n <= 0x400
}

fn v3_tokens_in_cmd(input: &[u8]) -> Option<Vec<Address>> {
    // Packed-path prefix matching is greedy; only run it on blobs whose word 3
    // is an ABI offset (Axiom/UR V3), not UR `0x10` nested actions.
    if let Ok((_, _, _, path, _)) =
        <(Address, U256, U256, Bytes, bool)>::abi_decode_params(input, false)
    {
        if word_is_small_offset(input, 3) {
            if let Some(t) = packed_v3_path_tokens(path.as_ref()) {
                return Some(t);
            }
        }
    }
    if !word_is_small_offset(input, 3) {
        return None;
    }
    let rel = word_u256(input, 3)?.to::<usize>();
    let payload = dyn_bytes_at(input, rel)?;
    packed_v3_path_tokens(payload)
}

fn abi_address_array_set(blob: &[u8]) -> HashSet<Address> {
    let mut out = HashSet::new();
    let nwords = blob.len() / 32;
    for w in 0..nwords {
        let Some(off) = word_u256(blob, w).and_then(|v| {
            if v.bit_len() > usize::BITS as usize {
                return None;
            }
            Some(v.to::<usize>())
        }) else {
            continue;
        };
        if off % 32 != 0 || off + 32 > blob.len() {
            continue;
        }
        let Some(n) = word_u256(blob, off / 32).and_then(|v| {
            if v.bit_len() > usize::BITS as usize {
                return None;
            }
            Some(v.to::<usize>())
        }) else {
            continue;
        };
        if !(1..=16).contains(&n) {
            continue;
        }
        let start = off + 32;
        if start + n * 32 > blob.len() {
            continue;
        }
        let mut addrs = Vec::with_capacity(n);
        let mut ok = true;
        for i in 0..n {
            let word = &blob[start + i * 32..start + i * 32 + 32];
            if !word[..12].iter().all(|b| *b == 0) {
                ok = false;
                break;
            }
            addrs.push(Address::from_slice(&word[12..32]));
        }
        if ok {
            out.extend(addrs);
        }
    }
    out
}

/// Decode venue for sidecar sells only. Never `claims` a leader tx — PatchedCopy
/// is the rewrite path, not a fold. `encode_sell` is `executeResolve([token])`
/// after the buy receipt named the bag.
pub struct PatchedVenue;

impl Venue for PatchedVenue {
    fn id(&self) -> VenueId {
        VenueId::Patched
    }
    fn claims(&self, _to: Address, _selector: [u8; 4], _idx: &WarmIndex) -> bool {
        false
    }
    fn decode(&self, _tx: &FeedTx, _idx: &WarmIndex) -> Decoded {
        Decoded::None
    }
    fn observe(&self, _tx: &FeedTx, _idx: &mut WarmIndex) {}
    fn encode_buy(
        &self,
        _t: &crate::types::LeaderTrade,
        _size: U256,
        _min_out: U256,
        _ctx: &EncodeCtx,
    ) -> Result<Call, EncodeSkip> {
        Err(EncodeSkip::NotUniswap)
    }
    fn encode_sell(
        &self,
        p: &Position,
        amount: U256,
        min_out: U256,
        ctx: &EncodeCtx,
    ) -> Result<Call, EncodeSkip> {
        if p.token.is_zero() || is_funding_asset(p.token) || !caps().resolve {
            return Err(EncodeSkip::NotUniswap);
        }
        Ok(encode_resolve(
            &[p.token],
            Address::ZERO,
            amount,
            min_out,
            ctx,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{address, Bytes, B256, U256};

    const SWAPPER: Address = address!("1111111111111111111111111111111111111111");
    const LEADER: Address = address!("2222222222222222222222222222222222222222");

    fn feed(input: Vec<u8>, value: U256) -> FeedTx {
        FeedTx {
            tx_hash: B256::ZERO,
            from: LEADER,
            to: address!("5555555555555555555555555555555555555555"),
            value,
            input: Bytes::from(input),
        }
    }

    #[test]
    fn word_aligned_value_is_replaced_with_size() {
        let v = U256::from(100u64);
        let size = U256::from(7u64);
        let mut input = vec![0x11, 0x22, 0x33, 0x44];
        input.extend_from_slice(&v.to_be_bytes::<32>());
        let tx = feed(input, v);
        let out = rewrite(&tx, SWAPPER, size, &PatchTable::default()).unwrap();
        assert_eq!(out.inner.value, size);
        assert_eq!(&out.inner.calldata[4..36], &size.to_be_bytes::<32>());
        assert!(out.rules.iter().any(|r| matches!(r, Rule::ValueWord)));
    }

    #[test]
    fn packed_value_same_width_is_replaced() {
        let v = U256::from(100_000_000_000_000_000u128);
        let size = U256::from(150_000_000_000_000_000u128);
        let needle = hex::decode("016345785d8a").unwrap();
        let mut input = vec![0x08, 0xc1, 0x28, 0x4c, 0, 0];
        input.extend_from_slice(&needle);
        input.extend_from_slice(&[0u8; 8]);
        let tx = feed(input, v);
        let out = rewrite(&tx, SWAPPER, size, &PatchTable::default()).unwrap();
        let want = hex::decode("0214e8348c4f").unwrap();
        assert!(
            out.inner.calldata.windows(6).any(|w| w == want),
            "packed size not found in {:?}",
            hex::encode(&out.inner.calldata)
        );
        assert!(out.rules.iter().any(|r| matches!(r, Rule::ValuePacked)));
    }

    #[test]
    fn value_zero_is_erc20_quoted() {
        let tx = feed(vec![0x11, 0x22, 0x33, 0x44], U256::ZERO);
        assert_eq!(
            rewrite(&tx, SWAPPER, U256::from(1), &PatchTable::default()).unwrap_err(),
            PatchSkip::Erc20Quoted
        );
    }

    #[test]
    fn calldata_under_4_is_too_short() {
        let tx = feed(vec![0x11, 0x22], U256::from(1));
        assert_eq!(
            rewrite(&tx, SWAPPER, U256::from(1), &PatchTable::default()).unwrap_err(),
            PatchSkip::CalldataTooShort
        );
    }

    #[test]
    fn pad32_leader_is_replaced_with_swapper() {
        let v = U256::from(9u64);
        let mut input = vec![0xaa, 0xbb, 0xcc, 0xdd];
        let mut word = [0u8; 32];
        word[12..].copy_from_slice(LEADER.as_slice());
        input.extend_from_slice(&word);
        let mut tx = feed(input, v);
        tx.from = LEADER;
        let out = rewrite(&tx, SWAPPER, v, &PatchTable::default()).unwrap();
        assert_eq!(&out.inner.calldata[16..36], SWAPPER.as_slice());
        assert!(out.rules.iter().any(|r| matches!(r, Rule::Recipient)));
    }

    #[test]
    fn unaligned_leader_addr_refuses() {
        let v = U256::from(1u64);
        let mut input = vec![0x11, 0x22, 0x33, 0x44, 0xff];
        input.extend_from_slice(LEADER.as_slice());
        let mut tx = feed(input, v);
        tx.from = LEADER;
        assert_eq!(
            rewrite(&tx, SWAPPER, v, &PatchTable::default()).unwrap_err(),
            PatchSkip::LeaderAddrPacked
        );
    }

    #[test]
    fn to_swapper_or_weth_is_ours() {
        let mut tx = feed(vec![0x11, 0x22, 0x33, 0x44], U256::from(1));
        tx.to = SWAPPER;
        assert_eq!(
            rewrite(&tx, SWAPPER, U256::from(1), &PatchTable::default()).unwrap_err(),
            PatchSkip::ToIsOurs
        );
        tx.to = crate::types::WETH;
        assert_eq!(
            rewrite(&tx, SWAPPER, U256::from(1), &PatchTable::default()).unwrap_err(),
            PatchSkip::ToIsOurs
        );
    }

    #[test]
    fn axiom_tip_only_is_not_a_buy() {
        let bin = include_bytes!("../testdata/axiom_7f08_v4_1a.bin");
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: LEADER,
            to: crate::axiom::AXIOM_ROUTER_2,
            value: U256::from(100_000_000_000_000u128),
            input: Bytes::copy_from_slice(bin),
        };
        assert_eq!(
            rewrite(&tx, SWAPPER, U256::from(1), &PatchTable::default()).unwrap_err(),
            PatchSkip::NotABuy
        );
    }

    fn axiom(bin: &[u8], value: u128) -> FeedTx {
        FeedTx {
            tx_hash: B256::ZERO,
            from: LEADER,
            to: crate::axiom::AXIOM_ROUTER_2,
            value: U256::from(value),
            input: Bytes::copy_from_slice(bin),
        }
    }

    fn skip_of(tx: &FeedTx) -> Result<Vec<Rule>, PatchSkip> {
        rewrite(
            tx,
            SWAPPER,
            U256::from(2_200_000_000_000_000u128),
            &PatchTable::default(),
        )
        .map(|r| r.rules)
    }

    #[test]
    fn axiom_fa3e33_curve_sell_is_not_a_buy_at_tip_value() {
        // The live 2026-09-10 row: `05382304`, value == 0x05 w2 == 0.0001 ETH.
        let bin = include_bytes!("../testdata/axiom_7f08_fa3e33.bin");
        assert_eq!(
            skip_of(&axiom(bin, 100_000_000_000_000)),
            Err(PatchSkip::NotABuy)
        );
    }

    #[test]
    fn axiom_sell_opcode_is_not_a_buy_even_with_value_above_tip() {
        // A sell must be refused by its command bytes, not by hoping the
        // leader's UI attaches exactly the tip. Before this gate, +1 wei copied
        // a curve sell through `forward`.
        for bin in [
            &include_bytes!("../testdata/axiom_7f08_fa3e33.bin")[..],
            &include_bytes!("../testdata/axiom_7f08_38.bin")[..],
            &include_bytes!("../testdata/axiom_7f08_v4_1a.bin")[..],
            &include_bytes!("../testdata/axiom_7f08_v4_1a_weth.bin")[..],
        ] {
            for value in [100_000_000_000_001u128, 10_000_000_000_000_000u128] {
                assert_eq!(
                    skip_of(&axiom(bin, value)),
                    Err(PatchSkip::NotABuy),
                    "sell copied at value {value}"
                );
            }
        }
    }

    #[test]
    fn axiom_buy_opcodes_rewrite_when_value_exceeds_tip() {
        assert_eq!(
            skip_of(&axiom(
                include_bytes!("../testdata/axiom_7f08_v4_19.bin"),
                32_253_058_224_000_000,
            )),
            Err(PatchSkip::AxiomForward)
        );
        assert_eq!(
            skip_of(&axiom(
                include_bytes!("../testdata/axiom_7f08_37.bin"),
                77_894_669_200_000_000,
            )),
            Err(PatchSkip::AxiomForward)
        );
        // Buy opcode but nothing above the tip: still not a buy.
        assert_eq!(
            skip_of(&axiom(
                include_bytes!("../testdata/axiom_7f08_v4_19.bin"),
                1_000_000_000_000_000,
            )),
            Err(PatchSkip::NotABuy)
        );
    }

    #[test]
    fn axiom_native_buy_zeroes_05_tip() {
        let bin = include_bytes!("../testdata/axiom_7f08_v4_19.bin");
        let value = U256::from(32_253_058_224_000_000u128);
        let size = U256::from(5_000_000_000_000_000u128);
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: LEADER,
            to: crate::axiom::AXIOM_ROUTER_2,
            value,
            input: Bytes::copy_from_slice(bin),
        };
        assert_eq!(
            rewrite(&tx, SWAPPER, size, &PatchTable::default()).unwrap_err(),
            PatchSkip::AxiomForward
        );
    }

    #[test]
    fn axiom_c255_buy_is_axiom_forward_not_patched() {
        let tx = axiom(
            include_bytes!("../testdata/axiom_c255_0522000019.bin"),
            101_000_000_000_000_000,
        );
        assert_eq!(skip_of(&tx), Err(PatchSkip::AxiomForward));
    }

    #[test]
    fn rewrite_never_replaces_the_leader_selector() {
        let cases: &[(&[u8], u128)] = &[
            (
                include_bytes!("../testdata/axiom_7f08_v4_19.bin"),
                32_253_058_224_000_000,
            ),
            (
                include_bytes!("../testdata/axiom_7f08_v4_1a.bin"),
                100_000_000_000_000,
            ),
            (
                include_bytes!("../testdata/axiom_40e56_buy.bin"),
                50_000_000_000_000_000,
            ),
        ];
        for (bin, value) in cases {
            let tx = FeedTx {
                tx_hash: B256::ZERO,
                from: LEADER,
                to: crate::axiom::AXIOM_ROUTER_2,
                value: U256::from(*value),
                input: Bytes::copy_from_slice(bin),
            };
            let Ok(out) = rewrite(
                &tx,
                SWAPPER,
                U256::from(1_000_000_000_000_000u128),
                &PatchTable::default(),
            ) else {
                continue;
            };
            assert_eq!(
                &out.inner.calldata[..4],
                &tx.input[..4],
                "selector flipped on {}",
                hex::encode(&tx.input[..4])
            );
        }
        let v = U256::from(50_000_000_000_000_000u128);
        let mut input = vec![0x39, 0xec, 0xce, 0x49];
        input.extend_from_slice(&U256::ZERO.to_be_bytes::<32>());
        input.extend_from_slice(&U256::from(123u64).to_be_bytes::<32>());
        let tx = feed(input, v);
        let out = rewrite(&tx, SWAPPER, v, &x39_min_out()).unwrap();
        assert_eq!(&out.inner.calldata[..4], &[0x39, 0xec, 0xce, 0x49]);
    }

    #[test]
    fn x39_min_out_word_is_zeroed_verbatim() {
        let v = U256::from(50_000_000_000_000_000u128);
        let mut input = vec![0x39, 0xec, 0xce, 0x49];
        input.extend_from_slice(&U256::ZERO.to_be_bytes::<32>());
        input.extend_from_slice(&U256::from(123u64).to_be_bytes::<32>());
        let tx = feed(input, v);
        let out = rewrite(&tx, SWAPPER, v, &x39_min_out()).unwrap();
        assert_eq!(&out.inner.calldata[36..68], &U256::ZERO.to_be_bytes::<32>());
        assert!(out.rules.iter().any(|r| matches!(r, Rule::Verbatim)));
        assert!(out.rules.iter().any(|r| matches!(r, Rule::MinOutZeroed(1))));
    }

    #[test]
    fn patched_rs_has_no_rpc() {
        let src = include_str!("patched.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap();
        for needle in ["Provider", "reqwest", "eth_call", "abi_encode"] {
            assert!(!prod.contains(needle), "{needle} in production patched.rs");
        }
    }

    #[test]
    fn sigma_selector_without_envelope_does_not_packed_slide() {
        // The three live ExitReverts were packed-slides of this selector.
        // A smashed 0x08c1284c blob must not invent a candidate.
        let meme = address!("a4b2aBE91b90a67b6Af3F19d9e5e9717B8E30520");
        let mut input = vec![0x08, 0xc1, 0x28, 0x4c];
        input.extend_from_slice(SIGMA_FEE_SINK.as_slice());
        input.extend_from_slice(meme.as_slice());
        input.extend_from_slice(GMGN_ROUTER.as_slice());
        let tx = feed(input, U256::from(1));
        let out = rewrite(&tx, SWAPPER, U256::from(1), &PatchTable::default()).unwrap();
        assert!(out.candidates.is_empty(), "ghosts {:#?}", out.candidates);
    }

    #[test]
    fn candidates_word_aligned_abi_address() {
        let meme = address!("a4b2aBE91b90a67b6Af3F19d9e5e9717B8E30520");
        let mut input = vec![0x11, 0x22, 0x33, 0x44];
        let mut word = [0u8; 32];
        word[12..].copy_from_slice(meme.as_slice());
        input.extend_from_slice(&word);
        let tx = feed(input, U256::from(1));
        let out = rewrite(&tx, SWAPPER, U256::from(1), &PatchTable::default()).unwrap();
        assert_eq!(out.candidates, vec![meme]);
    }

    #[test]
    fn candidates_drop_to_from_and_swapper() {
        let to = Address::repeat_byte(0x77);
        let mut input = vec![0x11, 0x22, 0x33, 0x44];
        input.extend_from_slice(to.as_slice());
        input.extend_from_slice(SWAPPER.as_slice());
        input.extend_from_slice(LEADER.as_slice());
        let mut tx = feed(input, U256::from(1));
        tx.to = to;
        assert!(
            candidates(&tx, SWAPPER).is_empty(),
            "{:?}",
            candidates(&tx, SWAPPER)
        );
    }

    fn assert_execute_meme_only(tx: &FeedTx, meme: Address) {
        let out = rewrite(
            tx,
            SWAPPER,
            U256::from(2_200_000_000_000_000u128),
            &PatchTable::default(),
        )
        .unwrap_or_else(|e| panic!("rewrite: {e:?}"));
        assert_eq!(
            out.candidates,
            vec![meme],
            "execute candidates must be the bought meme, got {:#?}",
            out.candidates
        );
    }

    fn assert_axiom_buy_not_forwarded(tx: &FeedTx) {
        assert_eq!(
            rewrite(
                tx,
                SWAPPER,
                U256::from(2_200_000_000_000_000u128),
                &PatchTable::default(),
            )
            .unwrap_err(),
            PatchSkip::AxiomForward
        );
    }

    #[test]
    fn axiom_v4_buy_candidates_are_the_meme_not_hook_or_sidecars() {
        // Live shape that packed resolve would probe. Before the fix: padding
        // ghost 0x0000000000569319…, V4 hook, and 0x23 sidecars.
        let tx = axiom(
            include_bytes!("../testdata/axiom_7f08_v4_19.bin"),
            32_253_058_224_000_000,
        );
        assert_axiom_buy_not_forwarded(&tx);
    }

    #[test]
    fn axiom_curve_buy_candidates_are_the_meme_not_sidecars() {
        // 0537: token is w0; sidecars live in the same blob as an address[].
        let tx = axiom(
            include_bytes!("../testdata/axiom_7f08_37.bin"),
            77_894_669_200_000_000,
        );
        assert_axiom_buy_not_forwarded(&tx);
    }

    #[test]
    fn axiom_v4_dynfee_and_40e56_buy_candidates_are_the_meme() {
        assert_axiom_buy_not_forwarded(&axiom(
            include_bytes!("../testdata/axiom_7f08_v4_19_dynfee.bin"),
            32_307_599_999_999_999,
        ));
        let mut tx = axiom(
            include_bytes!("../testdata/axiom_40e56_buy.bin"),
            97_932_079_550_000_000,
        );
        tx.to = crate::axiom::AXIOM_ROUTER;
        assert_axiom_buy_not_forwarded(&tx);
    }

    #[test]
    fn axiom_v3_buy_candidates_are_the_path_meme() {
        use crate::axiom::AxiomVenue;
        use crate::index::WarmIndex;
        use crate::types::Decoded;
        use crate::venue::Venue;
        let mut tx = axiom(
            include_bytes!("../testdata/axiom_40e56_v3_buy.bin"),
            41_812_159_513_897_070,
        );
        tx.to = crate::axiom::AXIOM_ROUTER;
        tx.from = address!("40e56fa7759c1bdc67764fcd76c8ee7bc9486c08");
        let Decoded::Exact(t) = AxiomVenue.decode(&tx, &WarmIndex::default()) else {
            panic!("fixture must still Exact-decode");
        };
        assert!(!t.is_sell);
        assert_axiom_buy_not_forwarded(&tx);
    }

    #[test]
    fn ur_native_v4_buy_candidates_are_the_meme() {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: address!("e90c0a6c84125e82b1f8f5f3167953e73338f964"),
            to: UR_ROUTER,
            value: U256::from(800_000_000_000_000_000u128),
            input: Bytes::copy_from_slice(include_bytes!("../testdata/ur_native_v4_buy.bin")),
        };
        assert_execute_meme_only(&tx, address!("b9972ca7188e511174947e3936a5315ac7073277"));
    }

    fn sigma_leftover(name: &str, value: u128) -> FeedTx {
        let path = format!("../testdata/sigma_2fd1_{name}.bin");
        FeedTx {
            tx_hash: B256::ZERO,
            from: address!("2fd1887e5d99014cb0b8884f06560ed20d65003d"),
            to: address!("55c20f86d1aac3282782ab7646e704cdbaf36599"),
            value: U256::from(value),
            input: Bytes::copy_from_slice(
                &std::fs::read(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("testdata")
                        .join(format!("sigma_2fd1_{name}.bin")),
                )
                .unwrap_or_else(|e| panic!("{path}: {e}")),
            ),
        }
    }

    #[test]
    fn sigma_2fd1_leftover_candidates_are_the_received_meme() {
        // Live packed ExitReverts: executeResolve probed packed-scan ghosts,
        // never the token that landed on B4.
        let cases = [
            ("p1", address!("7d6fad32bc892a28b7440ea735dd2d39c11c1e41")),
            ("p2", address!("be93e61fa10b98af4ec7fdd3d8789b16d5af6675")),
            ("p3", address!("bbe4b4db759c269897ad8c02f6c05f47546507bc")),
        ];
        for (name, meme) in cases {
            let tx = sigma_leftover(name, 100_000_000_000_000_000);
            assert_eq!(candidates(&tx, SWAPPER), vec![meme], "{name}");
        }
    }

    fn patched_pos(token: Address) -> Position {
        Position {
            token,
            amount: U256::from(1),
            funding_asset: WETH,
            route: crate::types::Route::Passthrough {
                to: Address::repeat_byte(0x55),
                selector: [0x08, 0xc1, 0x28, 0x4c],
                candidates: vec![],
            },
            venue: VenueId::Patched,
            leader: Address::repeat_byte(0xaa),
            exit_mode: crate::types::ExitMode::Packed,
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
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 1,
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
    fn patched_venue_sell_is_resolve_of_the_discovered_token() {
        use crate::encode::{executeResolveCall, with_caps, SwapperCaps};
        let meme = address!("7d6fad32bc892a28b7440ea735dd2d39c11c1e41");
        let ctx = EncodeCtx {
            swapper: SWAPPER,
            recipient: LEADER,
        };
        let on = SwapperCaps {
            pons_curve: false,
            resolve: true,
        };
        let call = with_caps(on, || {
            PatchedVenue
                .encode_sell(&patched_pos(meme), U256::from(9), U256::from(1), &ctx)
                .unwrap()
        });
        assert_eq!(call.to, SWAPPER);
        assert!(call.value.is_zero());
        let decoded = executeResolveCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.candidates, vec![meme]);
        assert!(decoded.quote.is_zero());
        assert_eq!(decoded.amountIn, U256::from(9));
        assert_eq!(decoded.minAmountOut, U256::from(1));
        with_caps(on, || {
            assert!(PatchedVenue
                .encode_sell(
                    &patched_pos(Address::ZERO),
                    U256::from(1),
                    U256::from(1),
                    &ctx
                )
                .is_err());
        });
    }

    fn leftover_census(tape: &str, leader: Address) -> (usize, usize, usize) {
        use crate::index::WarmIndex;
        use crate::replay::{detect_once, load_replay_text, summarize};
        use crate::roster::{LeaderCfg, Roster};
        use crate::state::DeskState;
        use crate::types::VenueId;
        let text = std::fs::read_to_string(tape).unwrap_or_else(|e| panic!("{tape}: {e}"));
        let txs = load_replay_text(&text).unwrap();
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.size_by_asset.insert(WETH, U256::from(1));
        roster.upsert(leader, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let rows = detect_once(&txs, false, &mut roster, &mut state, &mut idx);
        let s = summarize(&rows);
        let mut by_sel: std::collections::BTreeMap<String, usize> = Default::default();
        let patched_fire = rows
            .iter()
            .filter(|r| r.venue == Some(VenueId::Patched) && r.decision == "WouldFire")
            .inspect(|r| {
                let sel = r.selector.map(hex::encode).unwrap_or_default();
                *by_sel.entry(sel).or_insert(0) += 1;
            })
            .count();
        let exact_fire = rows
            .iter()
            .filter(|r| r.tier == "exact" && r.decision == "WouldFire")
            .count();
        eprintln!(
            "{} txs={} patched_would_fire={} exact_would_fire={} sigma={} axiom={} unknown={} patched_sels={:?}",
            tape,
            txs.len(),
            patched_fire,
            exact_fire,
            s.sigma,
            s.axiom,
            s.skip.get("unknown").copied().unwrap_or(0),
            by_sel
        );
        (patched_fire, exact_fire, s.sigma)
    }

    #[test]
    fn patched_copy_2fd1_leftovers_would_fire() {
        use alloy::primitives::address;
        let tape = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/testdata/leader_2fd1_30d.jsonl"
        );
        if !std::path::Path::new(tape).exists() {
            return;
        }
        let leader = address!("2fd1887e5d99014cb0b8884f06560ed20d65003d");
        let (patched_fire, exact_fire, sigma) = leftover_census(tape, leader);
        assert_eq!(sigma, 1306, "Exact still wins Sigma rows");
        assert_eq!(exact_fire, 600);
        assert_eq!(patched_fire, 992);
    }

    #[test]
    fn patched_copy_7f08_leftovers_would_fire() {
        use alloy::primitives::address;
        let tape = "/tmp/leader_7f08_30d.jsonl";
        if !std::path::Path::new(tape).exists() {
            return;
        }
        let leader = address!("7f08779b038a081ededc171a6401d54c7db41ee5");
        let (patched_fire, exact_fire, _) = leftover_census(tape, leader);
        assert_eq!(patched_fire, 33);
        assert_eq!(exact_fire, 33);
    }
}
