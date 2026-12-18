use crate::encode::{caps, encode_forward, encode_resolve, PATCHED_GAS_LIMIT, RESOLVE_GAS_LIMIT};
use crate::min_out::min_out;
use crate::patched;
use crate::proportion::buy_size;
use crate::roster::{Decision, Roster, SkipReason};
use crate::sign::{cached_max_fee_per_gas, eoa_covers, eoa_wei_cached, gas_limit, sign_call};
use crate::types::{
    is_funding_asset, Call, EncodeCtx, ExitMode, FeedTx, LeaderTrade, Position, Route, WETH,
};
use crate::venue::Venue;
use crate::wallets::{Claim, ClaimPair, WalletPool};
use alloy::primitives::{Address, U256};
use alloy::signers::local::PrivateKeySigner;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Mutex;

static APPROVED: Mutex<Vec<Address>> = Mutex::new(Vec::new());

pub fn token_approved(token: Address) -> bool {
    APPROVED.lock().map(|g| g.contains(&token)).unwrap_or(false)
}

pub fn note_approved(token: Address) {
    if token.is_zero() || is_funding_asset(token) {
        return;
    }
    if let Ok(mut g) = APPROVED.lock() {
        if !g.contains(&token) {
            g.push(token);
        }
    }
}

pub fn clear_approved_for_test() {
    if let Ok(mut g) = APPROVED.lock() {
        g.clear();
    }
}

/// Tests share the approve set. Hold this across a test that reads it.
#[allow(dead_code)]
pub fn lock_approvals() -> std::sync::MutexGuard<'static, ()> {
    static APPROVAL_TEST: Mutex<()> = Mutex::new(());
    APPROVAL_TEST.lock().unwrap_or_else(|p| p.into_inner())
}

/// Hop-0 `token_in`, with native folded into WETH: the swapper bridges
/// WETH↔ETH before hop 0 (MirrorSwapper `unlockCallback`), so one
/// `size_by_asset[WETH]` row and one WETH float serve both.
pub(crate) fn funding_asset(trade: &LeaderTrade) -> Address {
    match &trade.route {
        Route::Uniswap(hops) => match hops.first().map(|h| h.token_in) {
            Some(a) if a.is_zero() => WETH,
            Some(a) => a,
            None => Address::ZERO,
        },
        Route::Direct { .. } | Route::Passthrough { .. } => Address::ZERO,
    }
}

pub(crate) fn quoted_budget(
    max_fee: Option<u128>,
    eoa_wei: u128,
    gas_limit: u128,
) -> Result<u128, SkipReason> {
    let max_fee = max_fee.ok_or(SkipReason::GasBudget)?;
    if !eoa_covers(eoa_wei, gas_limit, max_fee) {
        Err(SkipReason::GasBudget)
    } else {
        Ok(max_fee)
    }
}

fn budget_for(route: &Route) -> Result<u128, SkipReason> {
    quoted_budget(cached_max_fee_per_gas(), eoa_wei_cached(), gas_limit(route))
}

pub fn prepare_buy(
    trade: &LeaderTrade,
    venue: &dyn Venue,
    roster: &Roster,
    pool: &mut WalletPool,
    signers: &HashMap<Address, PrivateKeySigner>,
) -> (Decision, Option<Vec<u8>>, Option<Claim>) {
    let Some(cfg) = roster.get(trade.leader) else {
        return (Decision::Skip(SkipReason::NotRoster), None, None);
    };
    let funding = funding_asset(trade);
    let Some(size) = buy_size(cfg, funding, trade.amount_in) else {
        return (Decision::Skip(SkipReason::NoSizeForAsset), None, None);
    };
    let (min_out_amt, _) = min_out(trade, size, cfg.slippage_for(trade), cfg.absolute_floor);
    let dry = EncodeCtx {
        swapper: Address::ZERO,
        recipient: Address::ZERO,
    };
    if venue.encode_buy(trade, size, min_out_amt, &dry).is_err() {
        return (Decision::Skip(SkipReason::NotEncodable), None, None);
    }
    let max_fee = match budget_for(&trade.route) {
        Ok(fee) => fee,
        Err(reason) => return (Decision::Skip(reason), None, None),
    };
    let Some(claim) = pool.claim(funding, size) else {
        return (Decision::Skip(SkipReason::NoWallet), None, None);
    };
    let ctx = crate::delegate::execute_ctx(
        claim.address,
        claim.swapper,
        pool.executes_as_eoa(claim.index),
    );
    let call = match venue.encode_buy(trade, size, min_out_amt, &ctx) {
        Ok(call) => call,
        Err(_) => {
            pool.rollback(claim.index);
            return (Decision::Skip(SkipReason::NotEncodable), None, None);
        }
    };
    let Some(signer) = signers.get(&claim.address) else {
        pool.rollback(claim.index);
        return (Decision::Skip(SkipReason::NotEncodable), None, None);
    };
    let raw = match catch_unwind(AssertUnwindSafe(|| {
        sign_call(signer, claim.nonce, &call, gas_limit(&trade.route), max_fee)
    })) {
        Ok(raw) => raw,
        Err(_) => {
            pool.rollback(claim.index);
            return (Decision::Skip(SkipReason::NotEncodable), None, None);
        }
    };
    (Decision::WouldFire, Some(raw), Some(claim))
}

pub struct PackedBurst {
    pub buy: Vec<u8>,
    pub claim: ClaimPair,
    pub sell_call: Call,
    pub sell_gas: u128,
    pub max_fee: u128,
}

/// Sign the MAX sell after the buy has been handed off.
pub fn sign_packed_sell(
    burst: &PackedBurst,
    signers: &HashMap<Address, PrivateKeySigner>,
) -> Option<Vec<u8>> {
    let signer = signers.get(&burst.claim.address)?;
    catch_unwind(AssertUnwindSafe(|| {
        sign_call(
            signer,
            burst.claim.sell_nonce,
            &burst.sell_call,
            burst.sell_gas,
            burst.max_fee,
        )
    }))
    .ok()
}

fn packed_encode_pos(trade: &LeaderTrade, size: U256, funding: Address, floor: U256) -> Position {
    Position {
        token: trade.token,
        amount: size,
        funding_asset: funding,
        route: trade.route.clone(),
        venue: trade.venue,
        leader: trade.leader,
        exit_mode: ExitMode::Packed,
        sold: U256::ZERO,
        carry: U256::ZERO,
        fill_known: false,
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
        exit_min_out: floor,
        outstanding: Vec::new(),
        exit_reverts: 0,
        settled_block: None,
        broadcast_at: None,
        seen_at: None,
        cost: size,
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

pub fn prepare_packed(
    trade: &LeaderTrade,
    venue: &dyn Venue,
    roster: &Roster,
    pool: &mut WalletPool,
    signers: &HashMap<Address, PrivateKeySigner>,
) -> (Decision, Option<PackedBurst>) {
    let Some(cfg) = roster.get(trade.leader) else {
        return (Decision::Skip(SkipReason::NotRoster), None);
    };
    let funding = funding_asset(trade);
    let Some(size) = buy_size(cfg, funding, trade.amount_in) else {
        return (Decision::Skip(SkipReason::NoSizeForAsset), None);
    };
    let (min_out_amt, _) = min_out(trade, size, cfg.slippage_for(trade), cfg.absolute_floor);
    let dry = EncodeCtx {
        swapper: Address::ZERO,
        recipient: Address::ZERO,
    };
    if venue.encode_buy(trade, size, min_out_amt, &dry).is_err() {
        return (Decision::Skip(SkipReason::NotEncodable), None);
    }
    let pos = packed_encode_pos(trade, size, funding, cfg.absolute_floor);
    // Sell is signed before the buy fills. Token out is unknown here;
    // Uniswap `execute` resolves `U256::MAX` to hop-0 balance on-chain. A Pons
    // `Direct` bag under the kind-3 cap sells through `execute` too (the bag
    // lands in the swapper), so it gets the same balance sentinel. Without the
    // cap the EOA sells straight to the curve and `size` stays (pre-fill units).
    let sell_amount = match &trade.route {
        Route::Uniswap(_) => U256::MAX,
        Route::Direct { .. } if crate::encode::caps().pons_curve => U256::MAX,
        Route::Direct { .. } | Route::Passthrough { .. } => size,
    };
    if venue
        .encode_sell(&pos, sell_amount, cfg.absolute_floor, &dry)
        .is_err()
    {
        return (Decision::Skip(SkipReason::NotEncodable), None);
    }
    let max_fee = match budget_for(&trade.route) {
        Ok(fee) => fee,
        Err(reason) => return (Decision::Skip(reason), None),
    };
    if pool.reserved(0) {
        return (Decision::Skip(SkipReason::InFlight), None);
    }
    let Some(claim) = pool.claim_pair(funding, size) else {
        return (Decision::Skip(SkipReason::NoWallet), None);
    };
    let ctx = crate::delegate::execute_ctx(
        claim.address,
        claim.swapper,
        pool.executes_as_eoa(claim.index),
    );
    let buy_call = match venue.encode_buy(trade, size, min_out_amt, &ctx) {
        Ok(call) => call,
        Err(_) => {
            pool.rollback_pair(claim.index);
            return (Decision::Skip(SkipReason::NotEncodable), None);
        }
    };
    let sell_call = match venue.encode_sell(&pos, sell_amount, cfg.absolute_floor, &ctx) {
        Ok(call) => call,
        Err(_) => {
            pool.rollback_pair(claim.index);
            return (Decision::Skip(SkipReason::NotEncodable), None);
        }
    };
    let Some(signer) = signers.get(&claim.address) else {
        pool.rollback_pair(claim.index);
        return (Decision::Skip(SkipReason::NotEncodable), None);
    };
    let sell_gas = gas_limit(&trade.route);
    let buy = match catch_unwind(AssertUnwindSafe(|| {
        sign_call(signer, claim.buy_nonce, &buy_call, sell_gas, max_fee)
    })) {
        Ok(raw) => raw,
        Err(_) => {
            pool.rollback_pair(claim.index);
            return (Decision::Skip(SkipReason::NotEncodable), None);
        }
    };
    (
        Decision::WouldFire,
        Some(PackedBurst {
            buy,
            claim,
            sell_call,
            sell_gas,
            max_fee,
        }),
    )
}

/// Follow-on buy on an open bag. `reserve`, not `claim`. Failures `unreserve`.
pub fn prepare_add(
    trade: &LeaderTrade,
    venue: &dyn Venue,
    amount: U256,
    min_out_amt: U256,
    pool: &mut WalletPool,
    signers: &HashMap<Address, PrivateKeySigner>,
    wallet_index: usize,
) -> (Decision, Option<Vec<u8>>, Option<Claim>) {
    let max_fee = match budget_for(&trade.route) {
        Ok(fee) => fee,
        Err(reason) => return (Decision::Skip(reason), None, None),
    };
    let Some(claim) = pool.reserve(wallet_index) else {
        return (Decision::Skip(SkipReason::InFlight), None, None);
    };
    let ctx = crate::delegate::execute_ctx(
        claim.address,
        claim.swapper,
        pool.executes_as_eoa(claim.index),
    );
    let call = match venue.encode_buy(trade, amount, min_out_amt, &ctx) {
        Ok(call) => call,
        Err(_) => {
            pool.unreserve(claim.index);
            return (Decision::Skip(SkipReason::NotEncodable), None, None);
        }
    };
    let Some(signer) = signers.get(&claim.address) else {
        pool.unreserve(claim.index);
        return (Decision::Skip(SkipReason::NotEncodable), None, None);
    };
    let raw = match catch_unwind(AssertUnwindSafe(|| {
        sign_call(signer, claim.nonce, &call, gas_limit(&trade.route), max_fee)
    })) {
        Ok(raw) => raw,
        Err(_) => {
            pool.unreserve(claim.index);
            return (Decision::Skip(SkipReason::NotEncodable), None, None);
        }
    };
    (Decision::WouldFire, Some(raw), Some(claim))
}

/// Sign a reverse sell. Failures `unreserve`.
pub fn prepare_sell(
    pos: &Position,
    amount: U256,
    venue: &dyn Venue,
    pool: &mut WalletPool,
    signers: &HashMap<Address, PrivateKeySigner>,
    min_out: U256,
) -> Result<(Vec<u8>, Claim), SkipReason> {
    let max_fee = budget_for(&pos.route)?;
    let Some((eoa, swapper)) = pool.pair(pos.wallet_index) else {
        return Err(SkipReason::InFlight);
    };
    let preview =
        crate::delegate::execute_ctx(eoa, swapper, pool.executes_as_eoa(pos.wallet_index));
    let call = match venue.encode_sell(pos, amount, min_out, &preview) {
        Ok(call) => call,
        Err(_) => return Err(SkipReason::NotEncodable),
    };
    // A sell aimed at the swapper pulls the bag off the fire EOA. That
    // transferFrom reverts until approve(swapper, MAX) has mined. Do not
    // take a nonce for a sell that cannot land.
    if call.to == swapper && !pos.token.is_zero() && !token_approved(pos.token) {
        return Err(SkipReason::InFlight);
    }
    let claim = pool.reserve(pos.wallet_index).ok_or(SkipReason::InFlight)?;
    let Some(signer) = signers.get(&claim.address) else {
        pool.unreserve(claim.index);
        return Err(SkipReason::NotEncodable);
    };
    match catch_unwind(AssertUnwindSafe(|| {
        sign_call(signer, claim.nonce, &call, gas_limit(&pos.route), max_fee)
    })) {
        Ok(raw) => Ok((raw, claim)),
        Err(_) => {
            pool.unreserve(claim.index);
            Err(SkipReason::NotEncodable)
        }
    }
}

pub fn shadow_fire(
    trade: &LeaderTrade,
    venue: &dyn Venue,
    roster: &Roster,
    pool: &mut WalletPool,
    signers: &HashMap<Address, PrivateKeySigner>,
) -> (Decision, Option<Vec<u8>>) {
    let (decision, raw, claim) = prepare_buy(trade, venue, roster, pool, signers);
    if let Some(c) = claim {
        pool.rollback(c.index);
    }
    (decision, raw)
}

fn patched_candidates(trade: &LeaderTrade, occupied: &[Address]) -> Vec<Address> {
    match &trade.route {
        Route::Passthrough { candidates, .. } => candidates
            .iter()
            .copied()
            .filter(|c| !c.is_zero() && !occupied.contains(c))
            .collect(),
        _ => Vec::new(),
    }
}

fn rewrite_forward(feed: &FeedTx, size: U256, ctx: &EncodeCtx) -> Result<Call, SkipReason> {
    let rewritten = patched::rewrite(feed, ctx.swapper, size, &patched::x39_min_out())
        .map_err(|_| SkipReason::NotEncodable)?;
    Ok(encode_forward(&rewritten.inner, &rewritten.candidates, ctx))
}

/// PatchedCopy buy: `forward` through the swapper. Native size from the WETH row.
pub fn prepare_patched(
    feed: &FeedTx,
    trade: &LeaderTrade,
    roster: &Roster,
    pool: &mut WalletPool,
    signers: &HashMap<Address, PrivateKeySigner>,
) -> (Decision, Option<Vec<u8>>, Option<Claim>) {
    let Some(cfg) = roster.get(trade.leader) else {
        return (Decision::Skip(SkipReason::NotRoster), None, None);
    };
    let Some(size) = buy_size(cfg, WETH, trade.amount_in) else {
        return (Decision::Skip(SkipReason::NoSizeForAsset), None, None);
    };
    let max_fee = match quoted_budget(
        cached_max_fee_per_gas(),
        eoa_wei_cached(),
        PATCHED_GAS_LIMIT,
    ) {
        Ok(fee) => fee,
        Err(reason) => return (Decision::Skip(reason), None, None),
    };
    let Some(claim) = pool.claim(WETH, size) else {
        return (Decision::Skip(SkipReason::NoWallet), None, None);
    };
    let ctx = EncodeCtx {
        swapper: claim.swapper,
        recipient: claim.address,
    };
    let call = match rewrite_forward(feed, size, &ctx) {
        Ok(call) => call,
        Err(reason) => {
            pool.rollback(claim.index);
            return (Decision::Skip(reason), None, None);
        }
    };
    let Some(signer) = signers.get(&claim.address) else {
        pool.rollback(claim.index);
        return (Decision::Skip(SkipReason::NotEncodable), None, None);
    };
    let raw = match catch_unwind(AssertUnwindSafe(|| {
        sign_call(signer, claim.nonce, &call, PATCHED_GAS_LIMIT, max_fee)
    })) {
        Ok(raw) => raw,
        Err(_) => {
            pool.rollback(claim.index);
            return (Decision::Skip(SkipReason::NotEncodable), None, None);
        }
    };
    (Decision::WouldFire, Some(raw), Some(claim))
}

/// Packed PatchedCopy: buy `forward` + sell `executeResolve`. Empty candidates or
/// `!caps().resolve` → caller should use [`prepare_patched`] (Single).
pub fn prepare_patched_packed(
    feed: &FeedTx,
    trade: &LeaderTrade,
    roster: &Roster,
    pool: &mut WalletPool,
    signers: &HashMap<Address, PrivateKeySigner>,
    occupied: &[Address],
) -> (Decision, Option<PackedBurst>) {
    let Some(cfg) = roster.get(trade.leader) else {
        return (Decision::Skip(SkipReason::NotRoster), None);
    };
    if !caps().resolve {
        return (Decision::Skip(SkipReason::NotEncodable), None);
    }
    let candidates = patched_candidates(trade, occupied);
    if candidates.is_empty() {
        return (Decision::Skip(SkipReason::NotEncodable), None);
    }
    let Some(size) = buy_size(cfg, WETH, trade.amount_in) else {
        return (Decision::Skip(SkipReason::NoSizeForAsset), None);
    };
    let max_fee = match quoted_budget(
        cached_max_fee_per_gas(),
        eoa_wei_cached(),
        PATCHED_GAS_LIMIT + RESOLVE_GAS_LIMIT,
    ) {
        Ok(fee) => fee,
        Err(reason) => return (Decision::Skip(reason), None),
    };
    if pool.reserved(0) {
        return (Decision::Skip(SkipReason::InFlight), None);
    }
    let Some(claim) = pool.claim_pair(WETH, size) else {
        return (Decision::Skip(SkipReason::NoWallet), None);
    };
    let ctx = EncodeCtx {
        swapper: claim.swapper,
        recipient: claim.address,
    };
    let buy_call = match rewrite_forward(feed, size, &ctx) {
        Ok(call) => call,
        Err(_) => {
            pool.rollback_pair(claim.index);
            return (Decision::Skip(SkipReason::NotEncodable), None);
        }
    };
    let sell_call = encode_resolve(
        &candidates,
        Address::ZERO,
        U256::MAX,
        cfg.absolute_floor,
        &ctx,
    );
    let Some(signer) = signers.get(&claim.address) else {
        pool.rollback_pair(claim.index);
        return (Decision::Skip(SkipReason::NotEncodable), None);
    };
    let buy = match catch_unwind(AssertUnwindSafe(|| {
        sign_call(
            signer,
            claim.buy_nonce,
            &buy_call,
            PATCHED_GAS_LIMIT,
            max_fee,
        )
    })) {
        Ok(raw) => raw,
        Err(_) => {
            pool.rollback_pair(claim.index);
            return (Decision::Skip(SkipReason::NotEncodable), None);
        }
    };
    (
        Decision::WouldFire,
        Some(PackedBurst {
            buy,
            claim,
            sell_call,
            sell_gas: RESOLVE_GAS_LIMIT,
            max_fee,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::e492::{E492Venue, E492_ROUTER};
    use crate::encode::executeCall;
    use crate::gmgn::{GmgnVenue, GMGN_ROUTER};
    use crate::index::WarmIndex;
    use crate::pons::{PonsVenue, PONS_LAB};
    use crate::roster::{LeaderCfg, SkipReason};
    use crate::sign::{set_base_fee_wei, set_eoa_wei, FEE_FLOOR_WEI};
    use crate::types::{Decoded, ExitMode, FeedTx, Position, Route, VenueId, USDG, WETH};
    use crate::wallets::Wallet;
    use alloy::consensus::{Transaction, TxEnvelope};
    use alloy::eips::eip2718::Decodable2718;
    use alloy::primitives::{address, Address, Bytes, B256, U256};
    use alloy::sol_types::SolCall;
    use std::collections::HashMap;

    const ANVIL_0: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
    const SWAPPER: Address = Address::repeat_byte(0x51);
    const E492_LEADER: Address = address!("2a16E2aAA49774d4446b1B5732872CF932396b00");
    const PONS_FROM: Address = address!("16F791becC3091037b337504bA5cE62C06EB5dfB");

    #[test]
    fn note_approved_is_sticky_and_ignores_funding() {
        let _guard = lock_approvals();
        clear_approved_for_test();
        let meme = Address::repeat_byte(0x44);
        assert!(!token_approved(meme));
        note_approved(meme);
        note_approved(meme);
        assert!(token_approved(meme));
        note_approved(WETH);
        note_approved(USDG);
        note_approved(Address::ZERO);
        assert!(!token_approved(WETH));
        assert!(!token_approved(USDG));
        assert!(!token_approved(Address::ZERO));
        clear_approved_for_test();
    }

    fn anvil() -> PrivateKeySigner {
        ANVIL_0.parse().unwrap()
    }

    fn funding_of(trade: &LeaderTrade) -> Address {
        funding_asset(trade)
    }

    fn pool_for(
        funding: Address,
        balance: U256,
    ) -> (
        WalletPool,
        PrivateKeySigner,
        HashMap<Address, PrivateKeySigner>,
    ) {
        let signer = anvil();
        let pool = WalletPool::new(vec![Wallet::seeded(
            signer.address(),
            SWAPPER,
            7,
            HashMap::from([(funding, balance)]),
        )]);
        let signers = HashMap::from([(signer.address(), anvil())]);
        set_base_fee_wei(FEE_FLOOR_WEI);
        set_eoa_wei(U256::from(1_000_000_000_000_000_000u64));
        (pool, signer, signers)
    }

    fn roster_sized(leader: Address, asset: Address, size: U256) -> Roster {
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.size_by_asset.insert(asset, size);
        roster.upsert(leader, cfg);
        roster
    }

    fn e492_trade(bin: &[u8]) -> LeaderTrade {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: E492_LEADER,
            to: E492_ROUTER,
            value: U256::ZERO,
            input: Bytes::copy_from_slice(bin),
        };
        match E492Venue.decode(&tx, &WarmIndex::default()) {
            Decoded::Exact(t) => t,
            other => panic!("exact e492, got {other:?}"),
        }
    }

    fn yoda_trade() -> LeaderTrade {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::repeat_byte(0xaa),
            to: GMGN_ROUTER,
            value: U256::from(250_000_000_000_000_000u64),
            input: Bytes::copy_from_slice(include_bytes!("../testdata/gmgn_yoda.bin")),
        };
        match GmgnVenue.decode(&tx, &WarmIndex::default()) {
            Decoded::Exact(t) => t,
            other => panic!("exact yoda, got {other:?}"),
        }
    }

    fn pons_launch_trade() -> LeaderTrade {
        let hex = include_str!("../testdata/pons_term.launchandbuy.hex").trim();
        let input = Bytes::from(
            alloy::primitives::hex::decode(hex.trim_start_matches("0x")).expect("term hex"),
        );
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: PONS_FROM,
            to: PONS_LAB,
            value: U256::from(1),
            input,
        };
        match PonsVenue.decode(&tx, &WarmIndex::default()) {
            Decoded::Exact(t) => t,
            other => panic!("exact pons, got {other:?}"),
        }
    }

    fn signed_env(raw: &[u8]) -> TxEnvelope {
        TxEnvelope::decode_2718(&mut &raw[..]).unwrap()
    }

    #[test]
    fn x17z_shadow_signs_and_rolls_back_nonce() {
        let trade = e492_trade(include_bytes!("../testdata/e492_x17z.bin"));
        let size = U256::from(100_000_000u64);
        let roster = roster_sized(trade.leader, USDG, size);
        let (mut pool, signer, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let (decision, signed) = shadow_fire(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::WouldFire);
        let raw = signed.expect("signed bytes");
        let env = signed_env(&raw);
        assert_eq!(env.recover_signer().unwrap(), signer.address());
        let decoded = executeCall::abi_decode(&env.input(), true).unwrap();
        assert_eq!(decoded.hops.len(), 2);
        assert_eq!(decoded.hops[0].tokenIn, USDG);
        assert_eq!(decoded.hops[0].tokenOut, WETH);
        assert!(decoded.hops[1].tokenIn.is_zero());
        assert_eq!(decoded.hops[1].tokenOut, trade.token);
        assert_eq!(decoded.hops[0].kind, 1);
        assert_eq!(decoded.hops[1].kind, 2);
        assert_eq!(pool.nonce(0), 7);
    }

    #[test]
    fn elon_shadow_signs_and_rolls_back_nonce() {
        let trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        let size = U256::from(100_000_000u64);
        let roster = roster_sized(trade.leader, USDG, size);
        let (mut pool, signer, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let (decision, signed) = shadow_fire(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::WouldFire);
        let raw = signed.expect("signed bytes");
        let env = signed_env(&raw);
        assert_eq!(env.recover_signer().unwrap(), signer.address());
        assert_eq!(env.to().into_to(), Some(SWAPPER));
        assert_eq!(env.value(), U256::ZERO);
        assert!(env.max_fee_per_gas() >= FEE_FLOOR_WEI);
        assert_eq!(env.max_priority_fee_per_gas(), Some(0));
        assert_eq!(pool.nonce(0), 7);
    }

    #[test]
    fn yoda_shadow_to_is_swapper_not_gmgn() {
        let trade = yoda_trade();
        let funding = funding_of(&trade);
        let size = U256::from(10_000_000_000_000_000u64);
        let roster = roster_sized(trade.leader, funding, size);
        let (mut pool, signer, signers) =
            pool_for(funding, U256::from(1_000_000_000_000_000_000u64));
        let (decision, signed) = shadow_fire(&trade, &GmgnVenue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::WouldFire);
        let env = signed_env(&signed.expect("signed"));
        assert_eq!(env.recover_signer().unwrap(), signer.address());
        assert_eq!(env.to().into_to(), Some(SWAPPER));
        assert_ne!(env.to().into_to(), Some(GMGN_ROUTER));
        assert_eq!(env.value(), U256::ZERO);
        assert_eq!(pool.nonce(0), 7);
    }

    #[test]
    fn pons_shadow_value_equals_size() {
        let trade = pons_launch_trade();
        let size = U256::from(12_345_678u64);
        let roster = roster_sized(trade.leader, Address::ZERO, size);
        let (mut pool, signer, signers) =
            pool_for(Address::ZERO, U256::from(1_000_000_000_000_000_000u64));
        let (decision, signed) = shadow_fire(&trade, &PonsVenue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::WouldFire);
        let env = signed_env(&signed.expect("signed"));
        assert_eq!(env.recover_signer().unwrap(), signer.address());
        assert_eq!(env.value(), size);
        assert_eq!(pool.nonce(0), 7);
    }

    #[test]
    fn cp_shadow_signs_and_rolls_back_nonce() {
        let trade = e492_trade(include_bytes!("../testdata/e492_cp.bin"));
        let size = U256::from(200_000_000u64);
        let roster = roster_sized(trade.leader, USDG, size);
        let (mut pool, signer, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let (decision, signed) = shadow_fire(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::WouldFire);
        let raw = signed.expect("signed bytes");
        let env = signed_env(&raw);
        assert_eq!(env.recover_signer().unwrap(), signer.address());
        let decoded = executeCall::abi_decode(&env.input(), true).unwrap();
        assert_eq!(decoded.hops.len(), 3);
        assert_eq!(decoded.hops[0].kind, 1);
        assert_eq!(decoded.hops[1].kind, 0);
        assert_eq!(decoded.hops[2].kind, 0);
        assert_eq!(pool.nonce(0), 7);
    }

    #[test]
    fn missing_size_for_weth_skips_no_size() {
        let trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        let roster = roster_sized(trade.leader, WETH, U256::from(100_000_000u64));
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let (decision, signed) = shadow_fire(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::Skip(SkipReason::NoSizeForAsset));
        assert!(signed.is_none());
        assert_eq!(pool.nonce(0), 7);
        assert!(pool.claim(USDG, U256::from(1)).is_some());
    }

    #[test]
    fn encode_skip_ct4_never_claims() {
        let mut trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        if let Route::Uniswap(ref mut hops) = trade.route {
            hops[0].command_type = 4;
        }
        let roster = roster_sized(trade.leader, USDG, U256::from(100_000_000u64));
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let (decision, signed) = shadow_fire(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::Skip(SkipReason::NotEncodable));
        assert!(signed.is_none());
        assert_eq!(pool.nonce(0), 7);
        assert!(pool.claim(USDG, U256::from(1)).is_some());
    }

    #[test]
    fn no_wallet_skips_unchanged() {
        let trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        let roster = roster_sized(trade.leader, USDG, U256::from(100_000_000u64));
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1));
        let (decision, signed) = shadow_fire(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::Skip(SkipReason::NoWallet));
        assert!(signed.is_none());
        assert_eq!(pool.nonce(0), 7);
    }

    #[test]
    fn detect_without_pool_stays_would_fire_with_empty_size_map() {
        use crate::detect::detect_txs;
        use crate::recover::RecoveredTx;
        use crate::state::DeskState;
        use crate::venue::Venue;

        let gmgn = GmgnVenue;
        let e492 = E492Venue;
        let pons = PonsVenue;
        let ur = crate::ur::UrVenue;
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(E492_LEADER, LeaderCfg::default());
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x51),
            from: E492_LEADER,
            to: Some(E492_ROUTER),
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
        }];
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );
        assert_eq!(rows[0].decision, "WouldFire");
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn detect_with_pool_empty_size_skips_no_size() {
        use crate::detect::{detect_txs, FireHook};
        use crate::recover::RecoveredTx;
        use crate::state::DeskState;
        use crate::venue::Venue;

        let gmgn = GmgnVenue;
        let e492 = E492Venue;
        let pons = PonsVenue;
        let ur = crate::ur::UrVenue;
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(E492_LEADER, LeaderCfg::default());
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x52),
            from: E492_LEADER,
            to: Some(E492_ROUTER),
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
        }];
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(FireHook {
                pool: &mut pool,
                signers: &signers,
                arm: false,
                contested: None,
                packed_out: None,
            }),
            None,
            None,
        );
        assert_eq!(rows[0].decision, "Skip(NoSizeForAsset)");
        assert!(rows[0].signed.is_none());
        assert_eq!(pool.nonce(0), 7);
    }

    #[test]
    fn detect_with_pool_shadow_tapes_signed_bytes() {
        use crate::detect::{detect_txs, FireHook};
        use crate::recover::RecoveredTx;
        use crate::state::DeskState;
        use crate::venue::Venue;

        let gmgn = GmgnVenue;
        let e492 = E492Venue;
        let pons = PonsVenue;
        let ur = crate::ur::UrVenue;
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.size_by_asset.insert(USDG, U256::from(100_000_000u64));
        roster.upsert(E492_LEADER, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x53),
            from: E492_LEADER,
            to: Some(E492_ROUTER),
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
        }];
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(FireHook {
                pool: &mut pool,
                signers: &signers,
                arm: false,
                contested: None,
                packed_out: None,
            }),
            None,
            None,
        );
        assert_eq!(rows[0].decision, "WouldFire");
        assert!(rows[0].signed.as_ref().is_some_and(|s| !s.is_empty()));
        assert_eq!(pool.nonce(0), 7);
    }

    #[test]
    fn exact_signed_bytes_identical_with_patched_toggle_on() {
        use crate::detect::{detect_txs, FireHook};
        use crate::recover::RecoveredTx;
        use crate::state::DeskState;
        use crate::venue::Venue;

        let gmgn = GmgnVenue;
        let e492 = E492Venue;
        let pons = PonsVenue;
        let ur = crate::ur::UrVenue;
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x54),
            from: E492_LEADER,
            to: Some(E492_ROUTER),
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
        }];
        let sign_with = |patched: bool| {
            let mut roster = Roster::default();
            let mut cfg = LeaderCfg::default();
            cfg.size_by_asset.insert(USDG, U256::from(100_000_000u64));
            roster.upsert(E492_LEADER, cfg);
            let mut state = DeskState::new();
            state.paused = false;
            state.patched_copy = patched;
            let mut idx = WarmIndex::default();
            let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
            let rows = detect_txs(
                &txs,
                false,
                &mut roster,
                &mut state,
                &mut idx,
                &venues,
                Some(FireHook {
                    pool: &mut pool,
                    signers: &signers,
                    arm: false,
                    contested: None,
                    packed_out: None,
                }),
                None,
                None,
            );
            rows[0].signed.clone()
        };
        assert_eq!(sign_with(false), sign_with(true));
    }

    fn roster_match(leader: Address, asset: Address, cap: U256) -> Roster {
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.match_leader = true;
        cfg.match_cap_by_asset.insert(asset, cap);
        roster.upsert(leader, cfg);
        roster
    }

    fn signed_amount_in(raw: &[u8]) -> U256 {
        let env = signed_env(raw);
        executeCall::abi_decode(&env.input(), true)
            .expect("execute")
            .amountIn
    }

    #[test]
    fn prepare_buy_match_leader_below_cap_uses_amount_in() {
        let mut trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        trade.amount_in = U256::from(97_000_000u64);
        let roster = roster_match(trade.leader, USDG, U256::from(200_000_000u64));
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let (decision, signed, claim) =
            prepare_buy(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::WouldFire);
        assert_eq!(
            signed_amount_in(&signed.expect("signed")),
            U256::from(97_000_000u64)
        );
        pool.rollback(claim.expect("claim").index);
    }

    #[test]
    fn prepare_buy_match_leader_above_cap_uses_cap() {
        let mut trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        trade.amount_in = U256::from(400_000_000u64);
        let roster = roster_match(trade.leader, USDG, U256::from(200_000_000u64));
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let (decision, signed, claim) =
            prepare_buy(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::WouldFire);
        assert_eq!(
            signed_amount_in(&signed.expect("signed")),
            U256::from(200_000_000u64)
        );
        pool.rollback(claim.expect("claim").index);
    }

    #[test]
    fn prepare_buy_match_leader_no_wallet_when_float_below_matched() {
        let mut trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        trade.amount_in = U256::from(97_000_000u64);
        let roster = roster_match(trade.leader, USDG, U256::from(200_000_000u64));
        let (mut pool, _, signers) = pool_for(USDG, U256::from(80_000_000u64));
        let (decision, signed, claim) =
            prepare_buy(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::Skip(SkipReason::NoWallet));
        assert!(signed.is_none());
        assert!(claim.is_none());
        assert_eq!(pool.nonce(0), 7);
    }

    #[test]
    fn prepare_buy_leaves_nonce_reserved() {
        let trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        let funding = funding_of(&trade);
        let (mut pool, _, signers) = pool_for(funding, U256::from(1_000_000_000u64));
        let roster = roster_sized(E492_LEADER, funding, U256::from(1));
        let (decision, signed, claim) =
            prepare_buy(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::WouldFire);
        assert!(signed.is_some());
        let claim = claim.expect("reserved");
        assert_eq!(pool.nonce(claim.index), 7);
        assert!(pool.claim(funding, U256::from(1)).is_none()); // in-flight
        pool.rollback(claim.index);
        assert!(pool.claim(funding, U256::from(1)).is_some());
    }

    #[test]
    fn prepare_packed_signs_two_nonces() {
        let trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        let funding = funding_of(&trade);
        let (mut pool, _, signers) = pool_for(funding, U256::from(1_000_000_000u64));
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::Packed;
        cfg.size_by_asset
            .insert(funding, U256::from(100_000_000u64));
        roster.upsert(trade.leader, cfg);
        let (decision, burst) = prepare_packed(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::WouldFire);
        let b = burst.unwrap();
        assert_eq!(b.claim.buy_nonce, 7);
        assert_eq!(b.claim.sell_nonce, 8);
        let sell = sign_packed_sell(&b, &signers).expect("sell");
        assert_ne!(b.buy, sell);
        let buy_tx = signed_env(&b.buy);
        let sell_tx = signed_env(&sell);
        assert_eq!(buy_tx.nonce(), 7);
        assert_eq!(sell_tx.nonce(), 8);
        assert!(pool.reserved(0));
        assert_eq!(pool.nonce(0), 7);
    }

    #[test]
    fn prepare_packed_sell_amount_is_uint256_max() {
        let trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        let funding = funding_of(&trade);
        let size = U256::from(100_000_000u64);
        let (mut pool, _, signers) = pool_for(funding, U256::from(1_000_000_000u64));
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::Packed;
        cfg.size_by_asset.insert(funding, size);
        roster.upsert(trade.leader, cfg);
        let (decision, burst) = prepare_packed(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::WouldFire);
        let b = burst.unwrap();
        let sell = sign_packed_sell(&b, &signers).expect("sell");
        assert_eq!(signed_amount_in(&b.buy), size);
        assert_eq!(signed_amount_in(&sell), U256::MAX);
    }

    #[test]
    fn prepare_packed_encode_fail_does_not_reserve() {
        let mut trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        trade.route = Route::Uniswap(vec![]);
        let funding = funding_of(&trade);
        let (mut pool, _, signers) = pool_for(funding, U256::from(1_000_000_000u64));
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::Packed;
        cfg.size_by_asset.insert(funding, U256::from(1));
        roster.upsert(trade.leader, cfg);
        let (decision, burst) = prepare_packed(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::Skip(SkipReason::NotEncodable));
        assert!(burst.is_none());
        assert!(!pool.reserved(0));
    }

    #[test]
    fn prepare_packed_reserved_is_inflight() {
        let trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        let funding = funding_of(&trade);
        let (mut pool, _, signers) = pool_for(funding, U256::from(1_000_000_000u64));
        pool.claim(funding, U256::from(1)).unwrap();
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::Packed;
        cfg.size_by_asset.insert(funding, U256::from(1));
        roster.upsert(trade.leader, cfg);
        let (decision, burst) = prepare_packed(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::Skip(SkipReason::InFlight));
        assert!(burst.is_none());
    }

    #[test]
    fn prepare_packed_signs_buy_only() {
        let src = include_str!("fire.rs");
        let start = src.find("pub fn prepare_packed").expect("prepare_packed");
        let rest = &src[start..];
        let end = rest.find("pub fn prepare_add").expect("prepare_add");
        let body = &rest[..end];
        assert_eq!(
            body.matches("sign_call").count(),
            1,
            "prepare_packed signs the buy only"
        );
        assert!(src.contains("pub fn sign_packed_sell"));
    }

    #[test]
    fn shadow_fire_still_rolls_back() {
        let trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        let funding = funding_of(&trade);
        let (mut pool, _, signers) = pool_for(funding, U256::from(1_000_000_000u64));
        let roster = roster_sized(E492_LEADER, funding, U256::from(1));
        let (decision, signed) = shadow_fire(&trade, &E492Venue, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::WouldFire);
        assert!(signed.is_some());
        assert_eq!(pool.nonce(0), 7);
        assert!(pool.claim(funding, U256::from(1)).is_some());
    }

    fn sell_pos(trade: &LeaderTrade, wallet_index: usize) -> Position {
        Position {
            token: trade.token,
            amount: U256::from(9),
            funding_asset: funding_of(trade),
            route: trade.route.clone(),
            venue: VenueId::E492,
            leader: trade.leader,
            exit_mode: ExitMode::Timer,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index,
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
    fn prepare_sell_reserves_next_nonce_after_buy_commit() {
        let trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        let funding = funding_of(&trade);
        let (mut pool, _, signers) = pool_for(funding, U256::from(1_000_000_000u64));
        let _guard = lock_approvals();
        let c = pool.claim(funding, U256::from(1)).unwrap();
        pool.commit(c.index);
        let pos = sell_pos(&trade, c.index);
        note_approved(pos.token);
        let (raw, claim) = prepare_sell(
            &pos,
            pos.amount,
            &E492Venue,
            &mut pool,
            &signers,
            U256::from(1),
        )
        .expect("sell");
        assert!(!raw.is_empty());
        assert_eq!(claim.nonce, 8);
        assert_eq!(pool.nonce(c.index), 8);
        pool.unreserve(c.index);
    }

    #[test]
    fn unapproved_swapper_sell_does_not_take_a_nonce() {
        let _guard = lock_approvals();
        clear_approved_for_test();
        let trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        let funding = funding_of(&trade);
        let (mut pool, _, signers) = pool_for(funding, U256::from(1_000_000_000u64));
        let c = pool.claim(funding, U256::from(1)).unwrap();
        pool.commit(c.index);
        let before = pool.nonce(c.index);
        let pos = sell_pos(&trade, c.index);
        let err = prepare_sell(
            &pos,
            pos.amount,
            &E492Venue,
            &mut pool,
            &signers,
            U256::from(1),
        )
        .unwrap_err();
        assert_eq!(err, SkipReason::InFlight);
        assert_eq!(pool.nonce(c.index), before, "allowance hold takes no nonce");
        note_approved(pos.token);
        let (raw, claim) = prepare_sell(
            &pos,
            pos.amount,
            &E492Venue,
            &mut pool,
            &signers,
            U256::from(1),
        )
        .expect("approved sell");
        assert!(!raw.is_empty());
        assert_eq!(claim.nonce, before);
        pool.unreserve(claim.index);
        clear_approved_for_test();
    }

    #[test]
    fn unapproved_eoa_sell_is_signed() {
        let _guard = lock_approvals();
        clear_approved_for_test();
        let trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        let funding = funding_of(&trade);
        let (mut pool, signer, signers) = pool_for(funding, U256::from(1_000_000_000u64));
        pool.set_execute_as_eoa(0, true);
        let c = pool.claim(funding, U256::from(1)).unwrap();
        pool.commit(c.index);
        let pos = sell_pos(&trade, c.index);
        assert!(!token_approved(pos.token));
        let (raw, claim) = prepare_sell(
            &pos,
            pos.amount,
            &E492Venue,
            &mut pool,
            &signers,
            U256::from(1),
        )
        .expect("eoa sell");
        let env = TxEnvelope::decode_2718(&mut raw.as_slice()).unwrap();
        assert_eq!(env.to().into_to(), Some(signer.address()));
        assert_eq!(env.value(), U256::ZERO);
        assert_eq!(claim.nonce, pool.nonce(c.index));
        pool.unreserve(claim.index);
        clear_approved_for_test();
    }

    #[test]
    fn prepare_add_reserves_next_nonce() {
        let trade = e492_trade(include_bytes!("../testdata/e492_elon.bin"));
        let funding = funding_of(&trade);
        let (mut pool, _, signers) = pool_for(funding, U256::from(1_000_000_000u64));
        let c = pool.claim(funding, U256::from(1)).unwrap();
        pool.commit(c.index);
        let (decision, signed, claim) = prepare_add(
            &trade,
            &E492Venue,
            U256::from(10),
            U256::from(1),
            &mut pool,
            &signers,
            c.index,
        );
        assert_eq!(decision, Decision::WouldFire);
        assert!(signed.is_some());
        assert_eq!(claim.expect("reserved").nonce, 8);
        assert!(prepare_add(
            &trade,
            &E492Venue,
            U256::from(10),
            U256::from(1),
            &mut pool,
            &signers,
            c.index,
        )
        .2
        .is_none());
    }

    #[test]
    fn quoted_budget_none_or_short_eoa_is_gas_budget() {
        assert_eq!(
            quoted_budget(None, 1_000_000_000_000_000_000, 1_600_000),
            Err(SkipReason::GasBudget)
        );
        let fee = 10 * FEE_FLOOR_WEI;
        assert_eq!(
            quoted_budget(Some(fee), 15_000_000_000_000_000, 1_600_000),
            Err(SkipReason::GasBudget)
        );
        assert_eq!(
            quoted_budget(Some(fee), 16_000_000_000_000_000, 1_600_000),
            Ok(fee)
        );
    }

    #[test]
    fn fire_source_never_commits_or_sends() {
        let src = include_str!("fire.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        assert!(!src.contains(concat!("commit", "(")));
        assert!(!src.contains(concat!("eth_sendRaw", "Transaction")));
        assert!(!src.contains(concat!("Dual", "Path")));
        assert!(!src.contains(concat!("req", "west")));
        assert!(!src.contains("resign_sell"));
    }

    #[test]
    fn funding_asset_maps_native_hop0_to_weth_for_uniswap_routes() {
        use crate::ur::{decode_ur, UR_ROUTER};
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::repeat_byte(0xe9),
            to: UR_ROUTER,
            value: U256::from(800_000_000_000_000_000u128),
            input: Bytes::copy_from_slice(include_bytes!("../testdata/ur_native_v4_buy.bin")),
        };
        let t = decode_ur(&tx).unwrap().trades.remove(0);
        assert_eq!(
            funding_asset(&t),
            WETH,
            "one WETH float serves native-keyed pools"
        );
        // WETH and USDG hop-0 are unchanged
        let e = e492_trade(include_bytes!("../testdata/e492_x17z.bin"));
        assert_eq!(funding_asset(&e), USDG);
    }

    #[test]
    fn prepare_min_out_uses_slippage_for() {
        let src = include_str!("fire.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        assert_eq!(src.matches("slippage_for").count(), 2);
        assert!(!src.contains("cfg.slippage_bps"));
    }

    #[test]
    fn prepare_buy_sizes_native_route_from_the_weth_row() {
        use crate::ur::{decode_ur, UrVenue, UR_ROUTER};
        let leader = Address::repeat_byte(0xe9);
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: leader,
            to: UR_ROUTER,
            value: U256::from(800_000_000_000_000_000u128),
            input: Bytes::copy_from_slice(include_bytes!("../testdata/ur_native_v4_buy.bin")),
        };
        let t = decode_ur(&tx).unwrap().trades.remove(0);
        // WETH row only; the pool has a WETH balance only. Native is never looked up.
        let roster = roster_sized(leader, WETH, U256::from(100_000_000_000_000u128));
        let (mut pool, _signer, signers) = pool_for(WETH, U256::MAX);
        let (decision, raw, _claim) = prepare_buy(&t, &UrVenue, &roster, &mut pool, &signers);
        assert!(matches!(decision, Decision::WouldFire), "{decision:?}");
        assert!(raw.is_some());
    }

    fn patched_native_buy() -> (FeedTx, LeaderTrade) {
        let leader = Address::repeat_byte(0xaa);
        let meme = address!("a4b2aBE91b90a67b6Af3F19d9e5e9717B8E30520");
        let to = Address::repeat_byte(0x77);
        let mut input = vec![0x11, 0x22, 0x33, 0x44];
        input.extend_from_slice(meme.as_slice());
        let size = U256::from(100_000_000_000_000u128);
        let feed = FeedTx {
            tx_hash: B256::ZERO,
            from: leader,
            to,
            value: size,
            input: Bytes::from(input),
        };
        let trade = LeaderTrade {
            tx_hash: feed.tx_hash,
            leader,
            venue: VenueId::Patched,
            token: Address::ZERO,
            amount_in: size,
            amount_out_min: U256::ZERO,
            route: Route::Passthrough {
                to,
                selector: feed.selector(),
                candidates: vec![meme],
            },
            min_out_basis: crate::types::MinOutBasis::None,
            is_sell: false,
            unknown_cmd: 0,
        };
        (feed, trade)
    }

    #[test]
    fn prepare_patched_signs_forward_to_swapper() {
        use crate::encode::forwardCall;
        let (feed, trade) = patched_native_buy();
        let size = U256::from(100_000_000_000_000u128);
        let roster = roster_sized(trade.leader, WETH, size);
        let (mut pool, signer, signers) = pool_for(WETH, U256::MAX);
        let (decision, raw, claim) = prepare_patched(&feed, &trade, &roster, &mut pool, &signers);
        assert_eq!(decision, Decision::WouldFire);
        let env = signed_env(&raw.expect("signed"));
        assert_eq!(env.recover_signer().unwrap(), signer.address());
        assert_eq!(env.to().into_to(), Some(SWAPPER));
        assert!(env.value().is_zero());
        match &env {
            TxEnvelope::Eip1559(s) => assert_eq!(s.tx().gas_limit, PATCHED_GAS_LIMIT),
            other => panic!("{other:?}"),
        }
        let decoded = forwardCall::abi_decode(&env.input(), true).unwrap();
        assert_eq!(decoded.to, Address::repeat_byte(0x77));
        assert_eq!(decoded.value, size);
        let rewritten = patched::rewrite(&feed, SWAPPER, size, &patched::x39_min_out()).unwrap();
        assert_eq!(decoded.tokens, rewritten.candidates);
        pool.rollback(claim.expect("claim").index);
    }

    #[test]
    fn prepare_patched_packed_signs_resolve_sell() {
        use crate::encode::{executeResolveCall, with_caps, SwapperCaps};
        let (feed, trade) = patched_native_buy();
        let size = U256::from(100_000_000_000_000u128);
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.size_by_asset.insert(WETH, size);
        cfg.exit_mode = ExitMode::Packed;
        roster.upsert(trade.leader, cfg);
        let (mut pool, _, signers) = pool_for(WETH, U256::MAX);
        let on = SwapperCaps {
            pons_curve: false,
            resolve: true,
        };
        let (decision, burst) = with_caps(on, || {
            prepare_patched_packed(&feed, &trade, &roster, &mut pool, &signers, &[])
        });
        assert_eq!(decision, Decision::WouldFire);
        let b = burst.expect("burst");
        let decoded = executeResolveCall::abi_decode(&b.sell_call.calldata, true).unwrap();
        assert_eq!(
            decoded.candidates,
            vec![address!("a4b2aBE91b90a67b6Af3F19d9e5e9717B8E30520")]
        );
        assert!(decoded.quote.is_zero());
        assert_eq!(decoded.amountIn, U256::MAX);
        assert_eq!(b.sell_gas, RESOLVE_GAS_LIMIT);
        assert_eq!(b.sell_call.to, SWAPPER);
        assert!(b.sell_call.value.is_zero());
        pool.rollback_pair(b.claim.index);
    }

    #[test]
    fn prepare_patched_packed_empty_candidates_is_not_encodable() {
        use crate::encode::{with_caps, SwapperCaps};
        let (feed, mut trade) = patched_native_buy();
        if let Route::Passthrough { candidates, .. } = &mut trade.route {
            candidates.clear();
        }
        let size = U256::from(100_000_000_000_000u128);
        let roster = roster_sized(trade.leader, WETH, size);
        let (mut pool, _, signers) = pool_for(WETH, U256::MAX);
        let on = SwapperCaps {
            pons_curve: false,
            resolve: true,
        };
        let (decision, burst) = with_caps(on, || {
            prepare_patched_packed(&feed, &trade, &roster, &mut pool, &signers, &[])
        });
        assert_eq!(decision, Decision::Skip(SkipReason::NotEncodable));
        assert!(burst.is_none());
        assert_eq!(pool.nonce(0), 7);
    }
}
