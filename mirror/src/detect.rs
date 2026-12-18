use crate::classify::{classify, is_static_known};
use crate::cmd::{apply_cmd, EngineCmd};
use crate::fire::{
    funding_asset, prepare_add, prepare_buy, prepare_packed, prepare_sell, sign_packed_sell,
    PackedBurst,
};
use crate::index::WarmIndex;
use crate::inventory::InventoryBook;
use crate::min_out::min_out;
use crate::patched::{self, PatchedSkip};
use crate::proportion::{buy_size, size_add, SizeOutcome};
use crate::recover::RecoveredTx;
use crate::roster::{decide_decoded, Decision, Roster, SkipReason};
use crate::state::DeskState;
use crate::tape::TapeRow;
use crate::tripwire::{decide_exit, ExitAction};
use crate::types::{
    Decoded, ExitMode, FeedTx, Fraction, MinOutBasis, Position, Route, VenueId, WETH,
};
use crate::venue::Venue;
use crate::wallets::WalletPool;
use alloy::primitives::{Address, B256, U256};
use alloy::signers::local::PrivateKeySigner;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

pub use crate::recover::warmup;

#[derive(Debug, Default, Clone)]
pub struct OpenBook {
    pub positions: Vec<Position>, // many tokens; one EOA
}

impl OpenBook {
    pub fn matching(&self, leader: Address, token: Address) -> Option<&Position> {
        if token.is_zero() {
            return None;
        }
        self.positions
            .iter()
            .find(|p| p.leader == leader && p.same_bag(token))
    }

    pub fn matching_mut(&mut self, leader: Address, token: Address) -> Option<&mut Position> {
        if token.is_zero() {
            return None;
        }
        self.positions
            .iter_mut()
            .find(|p| p.leader == leader && p.same_bag(token))
    }

    pub fn occupied_by_other(&self, token: Address, leader: Address) -> bool {
        if token.is_zero() {
            return false;
        }
        self.positions.iter().any(|p| {
            p.same_bag(token)
                && p.leader != leader
                && (p.our_hash.is_some() || p.pending_exit.is_some() || !p.amount.is_zero())
        })
    }

    pub fn queue_add_fill(&mut self, leader: Address, token: Address, hash: B256) {
        if let Some(p) = self.matching_mut(leader, token) {
            if !p.pending_fills.contains(&hash) {
                p.pending_fills.push(hash);
            }
        }
    }

    pub fn clear_pending_fill(&mut self, leader: Address, token: Address, hash: B256) {
        if let Some(p) = self.matching_mut(leader, token) {
            p.pending_fills.retain(|h| *h != hash);
        }
    }

    pub fn drop_our_hash(&mut self, hash: B256) -> bool {
        if let Some(i) = self.positions.iter().position(|p| p.our_hash == Some(hash)) {
            self.positions.remove(i);
            true
        } else {
            false
        }
    }

    pub fn drop_matching(&mut self, leader: Address, token: Address) -> bool {
        if let Some(i) = self
            .positions
            .iter()
            .position(|p| p.leader == leader && p.token == token)
        {
            self.positions.remove(i);
            true
        } else {
            false
        }
    }

    pub fn revert_sold(&mut self, leader: Address, token: Address, slice: U256) {
        if let Some(pos) = self.matching_mut(leader, token) {
            pos.sold = pos.sold.saturating_sub(slice);
        }
    }

    /// Failed first-buy only: drop the in-flight row for this `our_hash` when known,
    /// else the lone `!fill_known` row on that wallet (legacy one-bag path).
    pub fn drop_in_flight(&mut self, wallet_index: usize) -> bool {
        if let Some(i) = self
            .positions
            .iter()
            .position(|p| p.wallet_index == wallet_index && !p.fill_known && p.sold.is_zero())
        {
            self.positions.remove(i);
            true
        } else {
            false
        }
    }
}

pub struct ExitCtx<'a> {
    pub open: &'a mut OpenBook,
    pub inventory: &'a mut InventoryBook,
    pub queued: &'a mut Vec<EngineCmd>, // EnqueueTier2 / CorrectReceived later
}

pub struct FireHook<'a> {
    pub pool: &'a mut WalletPool,
    pub signers: &'a HashMap<Address, PrivateKeySigner>,
    /// When true, success leaves the claim reserved and tapes `claim_index`.
    /// When false, rollback after sign (shadow / no live send).
    pub arm: bool,
    /// Tokens with a venue trade in a *later* frame of the same drained batch
    /// (`inbox::contested_after`). Measurement only: the row gets
    /// `contested = true`, the decision does not change. Nothing here gates a
    /// buy on block count, wall time, or other flow; `min_out` is the floor.
    pub contested: Option<&'a HashSet<Address>>,
    /// Live packed fires collect the unsigned sell here so the bin can
    /// `hand_off` the buy before `sign_packed_sell`.
    pub packed_out: Option<&'a mut Vec<PackedBurst>>,
}

/// Tokens with any venue trade in this frame. Feeds `inbox::contested_after`.
/// Only claimed txs are decoded; the rest of the frame is not touched.
pub fn tokens_traded(
    txs: &[RecoveredTx],
    idx: &WarmIndex,
    venues: &[&dyn Venue],
) -> HashSet<Address> {
    let mut out = HashSet::new();
    for tx in txs {
        let Some(to) = tx.to else {
            continue;
        };
        let feed = FeedTx {
            tx_hash: tx.tx_hash,
            from: tx.from,
            to,
            value: tx.value,
            input: tx.input.clone(),
        };
        let Some(venue) = classify(feed.to, feed.selector(), idx, venues) else {
            continue;
        };
        match venue.decode(&feed, idx) {
            Decoded::Exact(t) | Decoded::Partial(t) if !t.token.is_zero() => {
                out.insert(t.token);
            }
            _ => {}
        }
    }
    out
}

/// PatchedCopy fallback. Exact/Partial never reach here. Rewrite is pure; this
/// task only stamps WouldFire. Send is gated later by `state.patched_copy`.
/// The `Err` is the reason, taped via [`PatchedSkip::taped`]; gate order is
/// chosen so the label names the first thing the operator can act on.
fn try_patched_copy(
    feed: &FeedTx,
    roster: &Roster,
    catchup: bool,
    paused: bool,
    decoded: &Decoded,
) -> Result<crate::types::LeaderTrade, PatchedSkip> {
    if matches!(decoded, Decoded::Exact(_) | Decoded::Partial(_)) {
        return Err(PatchedSkip::Decoded);
    }
    let cfg = roster.get(feed.from).ok_or(PatchedSkip::NotRoster)?;
    if paused {
        return Err(PatchedSkip::Paused);
    }
    if catchup {
        return Err(PatchedSkip::Catchup);
    }
    if !cfg.patched_copy {
        return Err(PatchedSkip::OptOut);
    }
    if feed.value.is_zero() {
        return Err(PatchedSkip::ValueZero);
    }
    if !cfg.min_leader_wei.is_zero() && feed.value < cfg.min_leader_wei {
        return Err(PatchedSkip::Dust);
    }
    let size = buy_size(cfg, WETH, feed.value).ok_or(PatchedSkip::NoWethSize)?;
    // Recipient patch needs an address; send is not in this task.
    let swapper = Address::repeat_byte(0x51);
    let rewritten = patched::rewrite(feed, swapper, size, &patched::x39_min_out())
        .map_err(PatchedSkip::Rewrite)?;
    Ok(crate::types::LeaderTrade {
        tx_hash: feed.tx_hash,
        leader: feed.from,
        venue: VenueId::Patched,
        token: Address::ZERO,
        amount_in: size,
        amount_out_min: U256::ZERO,
        route: Route::Passthrough {
            to: feed.to,
            selector: feed.selector(),
            candidates: rewritten.candidates,
        },
        min_out_basis: MinOutBasis::None,
        is_sell: false,
        unknown_cmd: 0,
    })
}

/// A sell that could not be signed (`InFlight`) stays on the position.
/// A full exit sets `claimed` so the sidecar dumps once the nonce is free.
/// A proportion slice is stored as a fraction of `rem` and is not added to
/// `sold` until it is actually signed.
fn hold_unsent_exit(pos: &mut Position, action: &ExitAction, rem: U256) {
    match action {
        ExitAction::Dump => {
            pos.claimed = true;
        }
        ExitAction::Slice(SizeOutcome::Send { slice, .. }) => {
            if slice.is_zero() {
                return;
            }
            if *slice >= rem || rem.is_zero() {
                pos.claimed = true;
                return;
            }
            let already = match pos.pending {
                Some(f) if !f.den.is_zero() => rem.saturating_mul(f.num) / f.den,
                _ => U256::ZERO,
            };
            let owed = already.saturating_add(*slice).min(rem);
            if owed >= rem {
                pos.claimed = true;
                pos.pending = None;
            } else {
                pos.pending = Some(Fraction {
                    num: owed,
                    den: rem,
                });
            }
        }
        _ => {}
    }
}

/// Sync detect pass: observe every venue, classify, decode, decide, tape.
///
/// Callers recover first. This function never recovers. Live passes `catchup`
/// as `false`; backlog frames arrive here router-filtered and are decided
/// exactly like live frames. `catchup` stays for replay tooling.
/// Persist is `DeskState::mark_seen` for roster `from` only; do not call
/// `DeskState::save`. Non-roster txs are still observed and classified.
///
/// `fire` is optional. When `None`, a `WouldFire` stays detect-only (replay
/// census without keys). Live leftover uses `Some` after claimed hand-off.
/// When `Some` and the decoded trade is Exact,
/// `prepare_buy` replaces the decision and signed bytes are stashed on the row.
/// Shadow mode (`arm: false`) rolls back the claim; arm mode reserves and opens
/// an in-flight position when `exit` is present.
pub fn detect_txs(
    txs: &[RecoveredTx],
    catchup: bool,
    roster: &mut Roster,
    state: &mut DeskState,
    idx: &mut WarmIndex,
    venues: &[&dyn Venue],
    mut fire: Option<FireHook<'_>>,
    mut exit: Option<&mut ExitCtx<'_>>,
    block_number: Option<u64>,
) -> Vec<TapeRow> {
    let mut rows = Vec::new();
    for tx in txs {
        let Some(to) = tx.to else {
            continue;
        };
        if (roster.get(tx.from).is_some() || roster.get(to).is_some())
            && !state.mark_seen(tx.tx_hash)
        {
            continue;
        }
        let feed = FeedTx {
            tx_hash: tx.tx_hash,
            from: tx.from,
            to,
            value: tx.value,
            input: tx.input.clone(),
        };
        if let Some(exit) = exit.as_deref_mut() {
            if let Some(pos) = exit
                .open
                .positions
                .iter_mut()
                .find(|p| p.our_hash == Some(tx.tx_hash))
            {
                if let (Some(ours), Some(leader)) = (block_number, pos.leader_block) {
                    pos.entry_delta = Some(ours as i64 - leader as i64);
                }
                if pos.seen_at.is_none() {
                    pos.seen_at = Some(Instant::now());
                }
                let mut row = TapeRow::miss(&feed, &Decision::WouldFire);
                row.decision = "OurFill".to_string();
                row.entry_delta = pos.entry_delta;
                row.our_hash = pos.our_hash;
                row.leader_seq = block_number;
                row.venue = Some(pos.venue);
                row.token = Some(pos.token);
                row.leader = pos.leader;
                rows.push(row);
                continue;
            }
        }
        for venue in venues {
            venue.observe(&feed, idx);
        }
        let classified = classify(feed.to, feed.selector(), idx, venues);
        let decoded_all: Vec<Decoded> = match classified {
            Some(venue) => venue.decode_all(&feed, idx),
            None => vec![Decoded::None],
        };
        // One tx can carry several independent swaps (UR). Every decision,
        // claim, inventory move and tape row below is per trade.
        for (trade_index, decoded) in decoded_all.into_iter().enumerate() {
            if let Decoded::Exact(trade) = &decoded {
                if trade.venue == VenueId::Ff49 {
                    crate::ff49::note_side(idx, trade.is_sell);
                }
            }
            let held_before = match &decoded {
                Decoded::Exact(trade) if !trade.is_sell => exit
                    .as_ref()
                    .is_some_and(|e| e.open.matching(trade.leader, trade.token).is_some()),
                _ => false,
            };
            let unadapted_reason = match (classified, &decoded) {
                (Some(v), Decoded::None) => v.unadapted(&feed),
                _ => None,
            };
            let mut decision = match classified {
                None if is_static_known(feed.to) => Decision::Skip(SkipReason::KnownUnadapted),
                Some(_) if unadapted_reason.is_some() => Decision::Skip(SkipReason::KnownUnadapted),
                _ => decide_decoded(roster, &decoded, catchup, state.paused),
            };
            if let Decoded::Exact(trade) = &decoded {
                if decision == Decision::WouldFire
                    && !trade.is_sell
                    && roster
                        .get(trade.leader)
                        .is_some_and(|c| c.after_leader_sell)
                {
                    let (rem, sold) = match exit.as_ref() {
                        Some(e) => (
                            e.inventory.remaining(trade.leader, trade.token),
                            e.inventory
                                .get(trade.leader, trade.token)
                                .map(|i| i.sold)
                                .unwrap_or(U256::ZERO),
                        ),
                        None => (U256::ZERO, U256::ZERO),
                    };
                    if rem.is_zero() || sold.is_zero() {
                        decision = Decision::Skip(SkipReason::AwaitingLeaderSell);
                    }
                }
            }
            let (patched_trade, patched_skip) =
                if classified.is_some_and(|v| v.id() == VenueId::Vault) {
                    (None, None)
                } else {
                    match try_patched_copy(&feed, roster, catchup, state.paused, &decoded) {
                        Ok(trade) => (Some(trade), None),
                        Err(skip) => (None, skip.taped()),
                    }
                };
            if patched_trade.is_some() {
                decision = Decision::WouldFire;
            }
            // Measured, never gated: the token traded again in a later frame we hold.
            let contested = match &decoded {
                Decoded::Exact(t) | Decoded::Partial(t) => fire
                    .as_ref()
                    .and_then(|f| f.contested)
                    .is_some_and(|c| c.contains(&t.token)),
                Decoded::None => false,
            };
            let mut signed = None;
            let mut packed_sell = None;
            let mut packed_sell_hash = None;
            let mut row_claim = None;
            let mut min_out_implied: Option<U256> = None;
            let mut our_hash = None;
            let mut exit_action = None;
            if decision == Decision::WouldFire {
                if let Decoded::Exact(trade) = &decoded {
                    if exit
                        .as_ref()
                        .is_some_and(|e| e.open.occupied_by_other(trade.token, trade.leader))
                    {
                        decision = Decision::Skip(SkipReason::AlreadyHeld);
                    } else {
                        let held = exit
                            .as_ref()
                            .is_some_and(|e| e.open.matching(trade.leader, trade.token).is_some());
                        let reenter = roster
                            .get(trade.leader)
                            .is_some_and(|c| c.mirrors_every_move());
                        if held && reenter {
                            if let (Some(fire), Some(venue), Some(exit_ctx)) =
                                (fire.as_mut(), classified, exit.as_deref_mut())
                            {
                                let their_before =
                                    exit_ctx.inventory.remaining(trade.leader, trade.token);
                                let funding = funding_asset(trade);
                                let cfg = roster.get(trade.leader);
                                let pos = exit_ctx.open.matching(trade.leader, trade.token);
                                if pos.is_none() {
                                    decision = Decision::Skip(SkipReason::Dust);
                                } else if cfg.is_some_and(|c| {
                                    c.add_cap_hit(pos.map(|p| p.adds_landed).unwrap_or(0))
                                }) {
                                    decision = Decision::Skip(SkipReason::AddCap);
                                } else if cfg.is_some_and(|c| c.match_leader) {
                                    match cfg.and_then(|c| buy_size(c, funding, trade.amount_in)) {
                                        None => {
                                            decision = Decision::Skip(SkipReason::NoSizeForAsset);
                                        }
                                        Some(size) => {
                                            let (min_out_amt, _) = min_out(
                                                trade,
                                                size,
                                                cfg.map(|c| c.slippage_for(trade)).unwrap_or(0),
                                                cfg.map(|c| c.absolute_floor)
                                                    .unwrap_or(U256::from(1)),
                                            );
                                            let (fired, raw, claim) = prepare_add(
                                                trade,
                                                venue,
                                                size,
                                                min_out_amt,
                                                fire.pool,
                                                fire.signers,
                                                pos.expect("held").wallet_index,
                                            );
                                            decision = fired;
                                            signed = raw;
                                            if let Some(c) = claim {
                                                if fire.arm && !catchup {
                                                    row_claim = Some(c.index);
                                                    our_hash = signed
                                                        .as_deref()
                                                        .and_then(crate::recover::signed_hash);
                                                    if let Some(h) = our_hash {
                                                        exit_ctx.open.queue_add_fill(
                                                            trade.leader,
                                                            trade.token,
                                                            h,
                                                        );
                                                    }
                                                    exit_action = Some("Add".into());
                                                } else {
                                                    fire.pool.unreserve(c.index);
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    let our_size =
                                        cfg.and_then(|c| c.size_by_asset.get(&funding).copied());
                                    match (pos, our_size) {
                                        (Some(_), None) => {
                                            decision = Decision::Skip(SkipReason::NoSizeForAsset);
                                        }
                                        (Some(pos), Some(our_size)) => match size_add(
                                            trade,
                                            our_size,
                                            their_before,
                                            cfg.map(|c| c.slippage_for(trade)).unwrap_or(0),
                                            cfg.map(|c| c.absolute_floor).unwrap_or(U256::from(1)),
                                            cfg.map(|c| c.exit_floor).unwrap_or_default(),
                                        ) {
                                            SizeOutcome::Send { slice, min_out_amt } => {
                                                let (fired, raw, claim) = prepare_add(
                                                    trade,
                                                    venue,
                                                    slice,
                                                    min_out_amt,
                                                    fire.pool,
                                                    fire.signers,
                                                    pos.wallet_index,
                                                );
                                                decision = fired;
                                                signed = raw;
                                                if let Some(c) = claim {
                                                    if fire.arm && !catchup {
                                                        row_claim = Some(c.index);
                                                        our_hash = signed
                                                            .as_deref()
                                                            .and_then(crate::recover::signed_hash);
                                                        if let Some(h) = our_hash {
                                                            exit_ctx.open.queue_add_fill(
                                                                trade.leader,
                                                                trade.token,
                                                                h,
                                                            );
                                                        }
                                                        exit_action = Some("Add".into());
                                                    } else {
                                                        fire.pool.unreserve(c.index);
                                                    }
                                                }
                                            }
                                            SizeOutcome::Carry { .. } => {
                                                decision = Decision::Skip(SkipReason::Dust);
                                            }
                                        },
                                        (None, _) => {
                                            decision = Decision::Skip(SkipReason::Dust);
                                        }
                                    }
                                }
                            }
                        } else if held {
                            decision = Decision::Skip(SkipReason::AlreadyHeld);
                        } else if let (Some(fire), Some(venue)) = (fire.as_mut(), classified) {
                            let packed = roster
                                .get(trade.leader)
                                .is_some_and(|c| c.exit_mode == ExitMode::Packed)
                                && trade.mint_known();
                            if packed {
                                let (fired, burst) =
                                    prepare_packed(trade, venue, roster, fire.pool, fire.signers);
                                decision = fired;
                                if let Some(b) = burst {
                                    if fire.arm && !catchup {
                                        signed = Some(b.buy.clone());
                                        row_claim = Some(b.claim.index);
                                        our_hash = crate::recover::signed_hash(&b.buy);
                                        let claim_index = b.claim.index;
                                        if let Some(out) = fire.packed_out.as_mut() {
                                            out.push(b);
                                        } else if let Some(sell) =
                                            sign_packed_sell(&b, fire.signers)
                                        {
                                            packed_sell_hash = crate::recover::signed_hash(&sell);
                                            packed_sell = Some(sell);
                                        }
                                        let size = roster
                                            .get(trade.leader)
                                            .and_then(|c| {
                                                buy_size(c, funding_asset(trade), trade.amount_in)
                                            })
                                            .unwrap_or(U256::ZERO);
                                        let delay_k = roster
                                            .get(trade.leader)
                                            .and_then(|c| c.sell_after_blocks)
                                            .unwrap_or(0);
                                        if let Some(exit_ctx) = exit.as_deref_mut() {
                                            exit_ctx.open.positions.push(Position {
                                                token: trade.token,
                                                amount: size,
                                                funding_asset: funding_asset(trade),
                                                route: trade.route.clone(),
                                                venue: trade.venue,
                                                leader: trade.leader,
                                                exit_mode: ExitMode::Packed,
                                                sold: U256::ZERO,
                                                carry: U256::ZERO,
                                                fill_known: false,
                                                claimed: false,
                                                pending: None,
                                                wallet_index: claim_index,
                                                our_hash,
                                                pending_fills: Vec::new(),
                                                adds_landed: 0,
                                                pending_exit: packed_sell_hash,
                                                pending_exit_close: true,
                                                rejected_max_fee_wei: 0,
                                                leader_block: block_number,
                                                entry_delta: None,
                                                hold_secs: roster
                                                    .get(trade.leader)
                                                    .map(|cfg| cfg.hold_secs)
                                                    .unwrap_or(24),
                                                exit_min_out: roster
                                                    .get(trade.leader)
                                                    .map(|cfg| cfg.absolute_floor)
                                                    .unwrap_or(U256::from(1)),
                                                outstanding: Vec::new(),
                                                exit_reverts: 0,
                                                settled_block: None,
                                                broadcast_at: Some(Instant::now()),
                                                seen_at: None,
                                                cost: size,
                                                tp_bps: roster
                                                    .get(trade.leader)
                                                    .and_then(|c| c.tp_bps),
                                                sl_bps: roster
                                                    .get(trade.leader)
                                                    .and_then(|c| c.sl_bps),
                                                sell_after_blocks: roster
                                                    .get(trade.leader)
                                                    .and_then(|c| c.sell_after_blocks),
                                                delayed_sell: packed_sell
                                                    .clone()
                                                    .filter(|_| delay_k >= 1),
                                                mark_disarmed: false,
                                                tps: roster
                                                    .get(trade.leader)
                                                    .map(|c| c.tps.clone())
                                                    .unwrap_or_default(),
                                                tp_done: 0,
                                                pending_tp: false,
                                            });
                                        }
                                        exit_action = Some("Packed".into());
                                    } else {
                                        fire.pool.rollback_pair(b.claim.index);
                                    }
                                }
                            } else {
                                let (fired, raw, claim) =
                                    prepare_buy(trade, venue, roster, fire.pool, fire.signers);
                                decision = fired;
                                signed = raw;
                                if let Some(c) = claim {
                                    if fire.arm && !catchup {
                                        row_claim = Some(c.index);
                                        our_hash =
                                            signed.as_deref().and_then(crate::recover::signed_hash);
                                        if let Some(exit_ctx) = exit.as_deref_mut() {
                                            let cfg = roster.get(trade.leader);
                                            let cost = cfg
                                                .and_then(|c| {
                                                    buy_size(
                                                        c,
                                                        funding_asset(trade),
                                                        trade.amount_in,
                                                    )
                                                })
                                                .unwrap_or(U256::ZERO);
                                            exit_ctx.open.positions.push(Position {
                                                token: trade.token,
                                                amount: U256::ZERO,
                                                funding_asset: funding_asset(trade),
                                                route: trade.route.clone(),
                                                venue: trade.venue,
                                                leader: trade.leader,
                                                exit_mode: cfg
                                                    .map(|c| c.exit_mode)
                                                    .unwrap_or_default(),
                                                sold: U256::ZERO,
                                                carry: U256::ZERO,
                                                fill_known: false,
                                                claimed: false,
                                                pending: None,
                                                wallet_index: c.index,
                                                our_hash,
                                                pending_fills: Vec::new(),
                                                adds_landed: 0,
                                                pending_exit: None,
                                                pending_exit_close: false,
                                                rejected_max_fee_wei: 0,
                                                leader_block: block_number,
                                                entry_delta: None,
                                                hold_secs: roster
                                                    .get(trade.leader)
                                                    .map(|cfg| cfg.hold_secs)
                                                    .unwrap_or(24),
                                                exit_min_out: roster
                                                    .get(trade.leader)
                                                    .map(|cfg| cfg.absolute_floor)
                                                    .unwrap_or(U256::from(1)),
                                                outstanding: Vec::new(),
                                                exit_reverts: 0,
                                                settled_block: None,
                                                broadcast_at: Some(Instant::now()),
                                                seen_at: None,
                                                cost,
                                                tp_bps: cfg.and_then(|c| c.tp_bps),
                                                sl_bps: cfg.and_then(|c| c.sl_bps),
                                                sell_after_blocks: cfg
                                                    .and_then(|c| c.sell_after_blocks),
                                                delayed_sell: None,
                                                mark_disarmed: false,
                                                tps: cfg.map(|c| c.tps.clone()).unwrap_or_default(),
                                                tp_done: 0,
                                                pending_tp: false,
                                            });
                                        }
                                    } else {
                                        fire.pool.rollback(c.index);
                                    }
                                }
                            }
                        }
                    }
                }
                if signed.is_none() {
                    if let Some(pt) = patched_trade.as_ref() {
                        if let Some(fire) = fire.as_mut() {
                            if state.patched_copy && !catchup {
                                let occupied: Vec<Address> = exit
                                    .as_ref()
                                    .map(|e| {
                                        e.open
                                            .positions
                                            .iter()
                                            .map(|p| p.token)
                                            .filter(|t| !t.is_zero())
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let cands = match &pt.route {
                                    Route::Passthrough { candidates, .. } => candidates
                                        .iter()
                                        .copied()
                                        .filter(|c| !occupied.contains(c))
                                        .collect::<Vec<_>>(),
                                    _ => Vec::new(),
                                };
                                let want_packed = roster
                                    .get(pt.leader)
                                    .is_some_and(|c| c.exit_mode == ExitMode::Packed)
                                    && crate::encode::caps().resolve
                                    && !cands.is_empty();
                                if want_packed {
                                    let (fired, burst) = crate::fire::prepare_patched_packed(
                                        &feed,
                                        pt,
                                        roster,
                                        fire.pool,
                                        fire.signers,
                                        &occupied,
                                    );
                                    decision = fired;
                                    if let Some(b) = burst {
                                        if fire.arm {
                                            signed = Some(b.buy.clone());
                                            row_claim = Some(b.claim.index);
                                            our_hash = crate::recover::signed_hash(&b.buy);
                                            let claim_index = b.claim.index;
                                            if let Some(out) = fire.packed_out.as_mut() {
                                                out.push(b);
                                            } else if let Some(sell) =
                                                sign_packed_sell(&b, fire.signers)
                                            {
                                                packed_sell_hash =
                                                    crate::recover::signed_hash(&sell);
                                                packed_sell = Some(sell);
                                            }
                                            if let Some(exit_ctx) = exit.as_deref_mut() {
                                                let size = roster
                                                    .get(pt.leader)
                                                    .and_then(|c| buy_size(c, WETH, pt.amount_in))
                                                    .unwrap_or(U256::ZERO);
                                                let delay_k = roster
                                                    .get(pt.leader)
                                                    .and_then(|c| c.sell_after_blocks)
                                                    .unwrap_or(0);
                                                exit_ctx.open.positions.push(Position {
                                                    token: Address::ZERO,
                                                    amount: size,
                                                    funding_asset: WETH,
                                                    route: pt.route.clone(),
                                                    venue: VenueId::Patched,
                                                    leader: pt.leader,
                                                    exit_mode: ExitMode::Packed,
                                                    sold: U256::ZERO,
                                                    carry: U256::ZERO,
                                                    fill_known: false,
                                                    claimed: false,
                                                    pending: None,
                                                    wallet_index: claim_index,
                                                    our_hash,
                                                    pending_fills: Vec::new(),
                                                    adds_landed: 0,
                                                    pending_exit: packed_sell_hash,
                                                    pending_exit_close: true,
                                                    rejected_max_fee_wei: 0,
                                                    leader_block: block_number,
                                                    entry_delta: None,
                                                    hold_secs: roster
                                                        .get(pt.leader)
                                                        .map(|cfg| cfg.hold_secs)
                                                        .unwrap_or(24),
                                                    exit_min_out: roster
                                                        .get(pt.leader)
                                                        .map(|cfg| cfg.absolute_floor)
                                                        .unwrap_or(U256::from(1)),
                                                    outstanding: Vec::new(),
                                                    exit_reverts: 0,
                                                    settled_block: None,
                                                    broadcast_at: Some(Instant::now()),
                                                    seen_at: None,
                                                    cost: size,
                                                    tp_bps: roster
                                                        .get(pt.leader)
                                                        .and_then(|c| c.tp_bps),
                                                    sl_bps: roster
                                                        .get(pt.leader)
                                                        .and_then(|c| c.sl_bps),
                                                    sell_after_blocks: roster
                                                        .get(pt.leader)
                                                        .and_then(|c| c.sell_after_blocks),
                                                    delayed_sell: packed_sell
                                                        .clone()
                                                        .filter(|_| delay_k >= 1),
                                                    mark_disarmed: false,
                                                    tps: roster
                                                        .get(pt.leader)
                                                        .map(|c| c.tps.clone())
                                                        .unwrap_or_default(),
                                                    tp_done: 0,
                                                    pending_tp: false,
                                                });
                                            }
                                            exit_action = Some("Packed".into());
                                        } else {
                                            fire.pool.rollback_pair(b.claim.index);
                                        }
                                    }
                                } else {
                                    let (fired, raw, claim) = crate::fire::prepare_patched(
                                        &feed,
                                        pt,
                                        roster,
                                        fire.pool,
                                        fire.signers,
                                    );
                                    decision = fired;
                                    signed = raw;
                                    if let Some(c) = claim {
                                        if fire.arm {
                                            row_claim = Some(c.index);
                                            our_hash = signed
                                                .as_deref()
                                                .and_then(crate::recover::signed_hash);
                                            if let Some(exit_ctx) = exit.as_deref_mut() {
                                                exit_ctx.open.positions.push(Position {
                                                    token: Address::ZERO,
                                                    amount: U256::ZERO,
                                                    funding_asset: WETH,
                                                    route: pt.route.clone(),
                                                    venue: VenueId::Patched,
                                                    leader: pt.leader,
                                                    exit_mode: roster
                                                        .get(pt.leader)
                                                        .map(|cfg| cfg.exit_mode)
                                                        .unwrap_or_default(),
                                                    sold: U256::ZERO,
                                                    carry: U256::ZERO,
                                                    fill_known: false,
                                                    claimed: false,
                                                    pending: None,
                                                    wallet_index: c.index,
                                                    our_hash,
                                                    pending_fills: Vec::new(),
                                                    adds_landed: 0,
                                                    pending_exit: None,
                                                    pending_exit_close: false,
                                                    rejected_max_fee_wei: 0,
                                                    leader_block: block_number,
                                                    entry_delta: None,
                                                    hold_secs: roster
                                                        .get(pt.leader)
                                                        .map(|cfg| cfg.hold_secs)
                                                        .unwrap_or(24),
                                                    exit_min_out: roster
                                                        .get(pt.leader)
                                                        .map(|cfg| cfg.absolute_floor)
                                                        .unwrap_or(U256::from(1)),
                                                    outstanding: Vec::new(),
                                                    exit_reverts: 0,
                                                    settled_block: None,
                                                    broadcast_at: Some(Instant::now()),
                                                    seen_at: None,
                                                    cost: roster
                                                        .get(pt.leader)
                                                        .and_then(|c| {
                                                            buy_size(c, WETH, pt.amount_in)
                                                        })
                                                        .unwrap_or(U256::ZERO),
                                                    tp_bps: roster
                                                        .get(pt.leader)
                                                        .and_then(|c| c.tp_bps),
                                                    sl_bps: roster
                                                        .get(pt.leader)
                                                        .and_then(|c| c.sl_bps),
                                                    sell_after_blocks: roster
                                                        .get(pt.leader)
                                                        .and_then(|c| c.sell_after_blocks),
                                                    delayed_sell: None,
                                                    mark_disarmed: false,
                                                    tps: roster
                                                        .get(pt.leader)
                                                        .map(|c| c.tps.clone())
                                                        .unwrap_or_default(),
                                                    tp_done: 0,
                                                    pending_tp: false,
                                                });
                                            }
                                        } else {
                                            fire.pool.rollback(c.index);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            match &decoded {
                Decoded::Exact(trade) | Decoded::Partial(trade) => {
                    if !trade.is_sell
                        && decision == Decision::WouldFire
                        && signed.is_some()
                        && exit_action.as_deref() != Some("Add")
                    {
                        roster.note_token(trade.leader, trade.token);
                    }
                }
                Decoded::None => {}
            }
            if let Some(exit) = exit.as_deref_mut() {
                if let Decoded::Exact(trade) = &decoded {
                    if !trade.is_sell && roster.get(trade.leader).is_some() {
                        let after = roster
                            .get(trade.leader)
                            .is_some_and(|c| c.after_leader_sell);
                        if after {
                            if exit
                                .inventory
                                .remaining(trade.leader, trade.token)
                                .is_zero()
                            {
                                exit.inventory.reset(trade.leader, trade.token);
                            }
                        } else if !held_before {
                            exit.inventory.reset(trade.leader, trade.token);
                        }
                        exit.inventory.observe_exact(trade);
                    }
                }
            }
            let tripwire = exit.as_ref().is_some_and(|e| match &decoded {
                Decoded::Exact(trade) | Decoded::Partial(trade) => {
                    e.open.matching(trade.leader, trade.token).is_some()
                }
                Decoded::None => false,
            });
            if tripwire {
                if let Some(exit) = exit.as_deref_mut() {
                    let (leader, token) = match &decoded {
                        Decoded::Exact(trade) | Decoded::Partial(trade) => {
                            (trade.leader, trade.token)
                        }
                        Decoded::None => (Address::ZERO, Address::ZERO),
                    };
                    if let Some(pos) = exit.open.matching_mut(leader, token) {
                        let cfg = roster.get(leader);
                        let inv = exit.inventory.get(leader, token);
                        let slippage = match &decoded {
                            Decoded::Exact(t) | Decoded::Partial(t) => {
                                cfg.map(|c| c.slippage_for(t)).unwrap_or(0)
                            }
                            Decoded::None => cfg.map(|c| c.slippage_bps).unwrap_or(0),
                        };
                        let action = decide_exit(
                            &decoded,
                            pos,
                            inv,
                            catchup,
                            slippage,
                            cfg.map(|c| c.absolute_floor).unwrap_or_default(),
                            cfg.map(|c| c.exit_floor).unwrap_or_default(),
                            cfg.map(|c| c.exit_floor_bps).unwrap_or(0),
                        );
                        let timer = pos.exit_mode.ignores_leader_sells();
                        let fire_exit = !timer
                            && matches!(
                                &action,
                                ExitAction::Dump | ExitAction::Slice(SizeOutcome::Send { .. })
                            );
                        if fire_exit {
                            if let (Some(fire), Some(venue), Decoded::Exact(_)) =
                                (fire.as_mut(), classified, &decoded)
                            {
                                let rem = pos.amount.saturating_sub(pos.sold);
                                // Every mirror sell goes at the position's floor. The
                                // `Implied` figure is the leader's pre-impact quote; we
                                // sell after his impact, so on a thin pool it reverts
                                // (`Slippage()`, 2026-09-04 17:44) and leaves us holding
                                // what he just dumped. It is kept on the row as the cost.
                                let (amount, min_out, exhausted) = match &action {
                                    ExitAction::Dump => (rem, pos.exit_min_out, true),
                                    ExitAction::Slice(SizeOutcome::Send { slice, min_out_amt }) => {
                                        min_out_implied = Some(*min_out_amt);
                                        (*slice, pos.exit_min_out, *slice >= rem)
                                    }
                                    _ => (U256::ZERO, U256::from(1), false),
                                };
                                let close = pos.should_drop_on_exit(exhausted);
                                if exhausted {
                                    pos.claimed = true;
                                }
                                if amount.is_zero() {
                                    // Leader moved while we have nothing sized yet (add fill pending).
                                    if exhausted {
                                        pos.claimed = true;
                                    }
                                } else {
                                    match prepare_sell(
                                        pos,
                                        amount,
                                        venue,
                                        fire.pool,
                                        fire.signers,
                                        min_out,
                                    ) {
                                        Ok((raw, claim)) => {
                                            if fire.arm && !catchup {
                                                signed = Some(raw);
                                                row_claim = Some(claim.index);
                                                our_hash = signed
                                                    .as_deref()
                                                    .and_then(crate::recover::signed_hash);
                                                pos.sold = pos.sold.saturating_add(amount);
                                                pos.pending_tp = false;
                                                pos.pending = Some(Fraction {
                                                    num: amount,
                                                    den: U256::from(1),
                                                });
                                                if close {
                                                    pos.claimed = true;
                                                }
                                                exit_action = Some(if close {
                                                    "Dump".into()
                                                } else {
                                                    format!("{action:?}")
                                                });
                                            } else {
                                                fire.pool.unreserve(claim.index);
                                                apply_cmd(
                                                    pos,
                                                    exit.inventory,
                                                    EngineCmd::ApplyExit(action.clone()),
                                                );
                                                exit_action = Some(format!("{action:?}"));
                                            }
                                        }
                                        Err(reason) => {
                                            if reason == SkipReason::InFlight {
                                                hold_unsent_exit(pos, &action, rem);
                                            }
                                            decision = Decision::Skip(reason);
                                            exit_action = Some(format!("{action:?}"));
                                        }
                                    }
                                }
                            } else {
                                apply_cmd(
                                    pos,
                                    exit.inventory,
                                    EngineCmd::ApplyExit(action.clone()),
                                );
                                exit_action = Some(format!("{action:?}"));
                            }
                        } else if action == ExitAction::EnqueueTier2 {
                            exit.queued
                                .push(EngineCmd::ApplyExit(ExitAction::EnqueueTier2));
                            exit_action = Some(format!("{action:?}"));
                        } else {
                            apply_cmd(pos, exit.inventory, EngineCmd::ApplyExit(action.clone()));
                            if action != ExitAction::Ignore {
                                exit_action = Some(format!("{action:?}"));
                            }
                        }
                    }
                }
            }
            if let Some(exit) = exit.as_deref_mut() {
                if let Decoded::Exact(trade) = &decoded {
                    if trade.is_sell && roster.get(trade.leader).is_some() {
                        let after = roster
                            .get(trade.leader)
                            .is_some_and(|c| c.after_leader_sell);
                        if after || exit.open.matching(trade.leader, trade.token).is_some() {
                            exit.inventory.observe_exact(trade);
                        }
                    }
                }
            }
            let mut row = match (&decoded, &patched_trade) {
                (_, Some(trade)) => TapeRow::from_trade(trade, "patched", &decision),
                (Decoded::Exact(trade), _) => TapeRow::from_trade(trade, "exact", &decision),
                (Decoded::Partial(trade), _) => TapeRow::from_trade(trade, "partial", &decision),
                (Decoded::None, _) => TapeRow::miss(&feed, &decision),
            };
            row.signed = signed;
            row.signed_sell = packed_sell;
            row.sell_hash = packed_sell_hash;
            row.exit = exit_action;
            row.claim_index = row_claim;
            row.our_hash = our_hash;
            row.min_out_implied = min_out_implied;
            row.min_out_bps = match &decoded {
                Decoded::Exact(t) | Decoded::Partial(t)
                    if decision == Decision::WouldFire || min_out_implied.is_some() =>
                {
                    roster.get(t.leader).map(|c| c.slippage_for(t))
                }
                _ => None,
            };
            row.entry_delta = None;
            row.leader_seq = block_number;
            row.contested = contested;
            row.trade_index = classified.map(|_| trade_index as u8);
            row.to = Some(feed.to);
            row.selector = Some(feed.selector());
            row.unadapted_reason = unadapted_reason;
            row.patched_skip = patched_skip;
            rows.push(row);
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::EngineCmd;
    use crate::e492::E492_ROUTER;
    use crate::gmgn::{swapCall, SwapCommand};
    use crate::gmgn::{GmgnVenue, GMGN_ROUTER, GMGN_SWAP};
    use crate::index::WarmIndex;
    use crate::inventory::InventoryBook;
    use crate::pons::{PonsVenue, PONS_LAB};
    use crate::recover::{recover_one, RecoveredTx};
    use crate::roster::{LeaderCfg, Roster};
    use crate::state::DeskState;
    use crate::tripwire::ExitAction;
    use crate::types::{ExitMode, Route, VenueId, USDG, WETH};
    use crate::venue::Venue;
    use alloy::primitives::{address, Address, Bytes, B256, U256};
    use alloy::sol;
    use alloy::sol_types::SolCall;
    use std::collections::HashMap;

    const GOLDEN: Address = address!("668698b46a4bcd1c7396646c7bd628a6ed864f8d");
    const FROM: Address = address!("16F791becC3091037b337504bA5cE62C06EB5dfB");
    const TOKEN: Address = address!("8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB");
    const CURVE: Address = address!("564E6853531D5b007C1c60aeC7784B4F4c251D64");
    const LEADER: Address = address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");

    sol! {
        function buy(uint256 quoteIn, uint256 minTokensOut, address recipient)
            external
            payable
            returns (uint256 tokensOut);
    }

    fn venues() -> (
        GmgnVenue,
        crate::e492::E492Venue,
        PonsVenue,
        crate::ur::UrVenue,
    ) {
        (
            GmgnVenue,
            crate::e492::E492Venue,
            PonsVenue,
            crate::ur::UrVenue,
        )
    }

    fn term_launch_input() -> Bytes {
        let hex = include_str!("../testdata/pons_term.launchandbuy.hex").trim();
        Bytes::from(alloy::primitives::hex::decode(hex.trim_start_matches("0x")).expect("term hex"))
    }

    fn gmgn_leader_buy(hash_byte: u8) -> RecoveredTx {
        RecoveredTx {
            tx_hash: B256::repeat_byte(hash_byte),
            from: LEADER,
            to: Some(crate::gmgn::GMGN_ROUTER),
            value: U256::from(250_000_000_000_000_000u64),
            input: Bytes::copy_from_slice(include_bytes!("../testdata/gmgn_yoda.bin")),
        }
    }

    #[test]
    fn detect_modules_have_no_io_needles() {
        for (name, src) in [
            ("detect.rs", include_str!("detect.rs")),
            ("gmgn.rs", include_str!("gmgn.rs")),
            ("e492.rs", include_str!("e492.rs")),
            ("pons.rs", include_str!("pons.rs")),
            ("classify.rs", include_str!("classify.rs")),
            ("roster.rs", include_str!("roster.rs")),
            ("tape.rs", include_str!("tape.rs")),
            ("index.rs", include_str!("index.rs")),
            ("types.rs", include_str!("types.rs")),
            ("venue.rs", include_str!("venue.rs")),
            ("vault.rs", include_str!("vault.rs")),
        ] {
            for needle in [
                concat!("to", "kio"),
                concat!("req", "west"),
                concat!("Pro", "vider"),
                concat!("Tcp", "Stream"),
                concat!("std", "::", "fs"),
            ] {
                assert!(!src.contains(needle), "{name} {needle}");
            }
        }
    }

    #[test]
    fn catchup_observes_launch_but_does_not_would_fire() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(FROM, LeaderCfg::default());
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();

        let launch = RecoveredTx {
            tx_hash: B256::repeat_byte(0x01),
            from: FROM,
            to: Some(PONS_LAB),
            value: U256::from(1),
            input: term_launch_input(),
        };
        let buy = RecoveredTx {
            tx_hash: B256::repeat_byte(0x02),
            from: FROM,
            to: Some(CURVE),
            value: U256::from(123u64),
            input: Bytes::from(
                buyCall {
                    quoteIn: U256::from(123u64),
                    minTokensOut: U256::from(456u64),
                    recipient: FROM,
                }
                .abi_encode(),
            ),
        };

        let rows = detect_txs(
            &[launch, buy],
            true,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );

        assert!(idx.is_pons_curve(CURVE));
        assert_eq!(idx.token_for_curve(CURVE), Some(TOKEN));
        assert!(rows.iter().all(|r| r.decision != "WouldFire"));
        assert!(rows.iter().any(|r| r.decision == "Skip(Catchup)"));
    }

    #[test]
    fn live_roster_hit_would_fire() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(LEADER, LeaderCfg::default());
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();

        let rows = detect_txs(
            &[gmgn_leader_buy(0x11)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );

        assert!(
            rows.iter().any(|r| r.decision == "WouldFire"),
            "expected WouldFire, got {:?}",
            rows.iter().map(|r| r.decision.as_str()).collect::<Vec<_>>()
        );
        assert_eq!(rows[0].venue, Some(VenueId::Gmgn));
    }

    #[test]
    fn patched_copy_unknown_native_buy_is_would_fire() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.size_by_asset
            .insert(WETH, U256::from(100_000_000_000_000u128));
        roster.upsert(LEADER, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x42),
            from: LEADER,
            to: Some(Address::repeat_byte(0x77)),
            value: U256::from(100_000_000_000_000_000u128),
            input: Bytes::from(vec![0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0]),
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
        assert_eq!(rows[0].venue, Some(VenueId::Patched));
        assert_eq!(rows[0].token, Some(Address::ZERO));
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn patched_copy_without_weth_size_is_not_would_fire() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(LEADER, LeaderCfg::default());
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0xaa),
            from: LEADER,
            to: Some(Address::repeat_byte(0x77)),
            value: U256::from(100_000_000_000_000_000u128),
            input: Bytes::from(vec![0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0]),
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
        assert_ne!(
            rows[0].decision, "WouldFire",
            "disarmed / no WETH size must not tape Patched WouldFire, got {:?}",
            rows[0].decision
        );
        assert_ne!(rows[0].venue, Some(VenueId::Patched));
        assert_eq!(rows[0].patched_skip, Some("no_weth_size"));
    }

    #[test]
    fn patched_copy_value_below_min_leader_wei_is_dust() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.min_leader_wei = U256::from(4_100_000_000_000_000u128);
        cfg.size_by_asset
            .insert(WETH, U256::from(2_200_000_000_000_000u128));
        roster.upsert(LEADER, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x44),
            from: LEADER,
            to: Some(Address::repeat_byte(0x77)),
            value: U256::from(4_099_999_999_999_999u128),
            input: Bytes::from(vec![0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0]),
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
        assert_ne!(rows[0].decision, "WouldFire");
        assert_ne!(rows[0].venue, Some(VenueId::Patched));
        assert_eq!(rows[0].patched_skip, Some("dust"));
    }

    #[test]
    fn patched_copy_value_at_min_leader_wei_still_rewrites() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.min_leader_wei = U256::from(4_100_000_000_000_000u128);
        cfg.size_by_asset
            .insert(WETH, U256::from(2_200_000_000_000_000u128));
        roster.upsert(LEADER, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x45),
            from: LEADER,
            to: Some(Address::repeat_byte(0x77)),
            value: U256::from(4_100_000_000_000_000u128),
            input: Bytes::from(vec![0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0]),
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
        assert_eq!(rows[0].venue, Some(VenueId::Patched));
        assert_eq!(rows[0].patched_skip, None);
    }

    #[test]
    fn detect_notes_token_via_below_dust_not_raw_amount() {
        let src = include_str!("detect.rs");
        let prod = src.split("mod tests").next().expect("tests module");
        assert!(prod.contains("decision == Decision::WouldFire"));
        assert!(prod.contains("signed.is_some()"));
        assert!(prod.contains("exit_action.as_deref() != Some(\"Add\")"));
        let old_guard = concat!("trade.amount_in", " >= ", "c.min_leader_wei");
        assert!(
            !prod.contains(old_guard),
            "old note_token guard must be gone"
        );
    }

    #[test]
    fn note_token_only_after_signed_new_bag_buy() {
        let src = include_str!("detect.rs");
        let prod = src.split("mod tests").next().expect("tests module");
        assert!(prod.contains("decision == Decision::WouldFire"));
        assert!(prod.contains("signed.is_some()"));
        assert!(prod.contains("exit_action.as_deref() != Some(\"Add\")"));
        let idx = prod.find("roster.note_token").expect("note_token");
        let window = &prod[idx.saturating_sub(400)..idx];
        assert!(window.contains("WouldFire"));
        assert!(window.contains("signed.is_some()"));
    }

    fn axiom_7f08_rows(bin: &[u8], value: u128, weth_size: Option<u128>) -> Vec<TapeRow> {
        let (gmgn, e492, pons, ur) = venues();
        let axiom = crate::axiom::AxiomVenue;
        let venues: [&dyn Venue; 5] = [&gmgn, &e492, &pons, &ur, &axiom];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        if let Some(s) = weth_size {
            cfg.size_by_asset.insert(WETH, U256::from(s));
        }
        roster.upsert(LEADER, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0xfa),
            from: LEADER,
            to: Some(crate::axiom::AXIOM_ROUTER_2),
            value: U256::from(value),
            input: Bytes::copy_from_slice(bin),
        }];
        detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        )
    }

    #[test]
    fn patched_copy_skip_reason_is_taped_on_rostered_unadapted_row() {
        // 0x19 buy layout with value == the 0x05 tip: Exact says TokenMismatch,
        // PatchedCopy refuses NotABuy. The row must say why, not just KnownUnadapted.
        let rows = axiom_7f08_rows(
            include_bytes!("../testdata/axiom_7f08_v4_19.bin"),
            1_000_000_000_000_000,
            Some(2_200_000_000_000_000),
        );
        assert_eq!(rows[0].decision, "Skip(KnownUnadapted)");
        assert_eq!(
            rows[0].unadapted_reason.map(|r| r.label()),
            Some("token_mismatch")
        );
        assert_eq!(rows[0].patched_skip, Some("not_a_buy"));
        assert_ne!(rows[0].venue, Some(VenueId::Patched));
    }

    #[test]
    fn patched_copy_skip_reason_absent_when_exact_decoded() {
        let rows = axiom_7f08_rows(
            include_bytes!("../testdata/axiom_7f08_v4_19.bin"),
            32_253_058_224_000_000,
            Some(2_200_000_000_000_000),
        );
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].tier, "exact");
        assert_eq!(rows[0].patched_skip, None);
    }

    #[test]
    fn axiom_c255_0522000019_tapes_exact_would_fire_not_patched() {
        let rows = axiom_7f08_rows(
            include_bytes!("../testdata/axiom_c255_0522000019.bin"),
            101_000_000_000_000_000,
            Some(6_000_000_000_000_000),
        );
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].tier, "exact");
        assert_eq!(rows[0].venue, Some(VenueId::Axiom));
        assert_eq!(
            rows[0].token,
            Some(address!("8cd7f3fc403d90195ea87cfe77df3cf0d488d013"))
        );
        assert_eq!(rows[0].patched_skip, None);
    }

    #[test]
    fn patched_copy_axiom_miss_tapes_axiom_forward() {
        let rows = axiom_7f08_rows(
            include_bytes!("../testdata/axiom_40e56_nocol.bin"),
            21_000_000_000_000_000,
            Some(2_200_000_000_000_000),
        );
        assert_eq!(rows[0].decision, "Skip(KnownUnadapted)");
        assert_ne!(rows[0].venue, Some(VenueId::Patched));
        assert_eq!(rows[0].patched_skip, Some("axiom_forward"));
    }

    #[test]
    fn axiom_fa3e33_curve_sell_is_leader_sell_not_known_unadapted() {
        // The 2026-09-10 operator row. Sell is now Exact, so the tape reads like
        // 40e56's x39 sells and PatchedCopy is never consulted.
        let rows = axiom_7f08_rows(
            include_bytes!("../testdata/axiom_7f08_fa3e33.bin"),
            100_000_000_000_000,
            Some(2_200_000_000_000_000),
        );
        assert_eq!(rows[0].decision, "Skip(LeaderSell)");
        assert_eq!(rows[0].venue, Some(VenueId::Axiom));
        assert_eq!(
            rows[0].token,
            Some(address!("5c25516487daf97a8d337914b9680954c2f633ca"))
        );
        assert_eq!(rows[0].unadapted_reason, None);
        assert_eq!(rows[0].patched_skip, None);
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn patched_copy_skip_reason_not_taped_for_non_roster() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0xab),
            from: Address::repeat_byte(0x99),
            to: Some(Address::repeat_byte(0x77)),
            value: U256::from(100_000_000_000_000_000u128),
            input: Bytes::from(vec![0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0]),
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
        assert_eq!(rows[0].patched_skip, None);
    }

    #[test]
    fn patched_copy_toggle_off_does_not_sign() {
        use crate::sign::{set_base_fee_wei, set_eoa_wei, FEE_FLOOR_WEI};
        use crate::wallets::{Wallet, WalletPool};
        use alloy::signers::local::PrivateKeySigner;
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.size_by_asset
            .insert(WETH, U256::from(100_000_000_000_000u128));
        roster.upsert(LEADER, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        state.patched_copy = false;
        let mut idx = WarmIndex::default();
        let signer: PrivateKeySigner =
            "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"
                .parse()
                .unwrap();
        let mut pool = WalletPool::new(vec![Wallet::seeded(
            signer.address(),
            Address::repeat_byte(0x51),
            7,
            HashMap::from([(WETH, U256::MAX)]),
        )]);
        let signers = HashMap::from([(signer.address(), signer)]);
        set_base_fee_wei(FEE_FLOOR_WEI);
        set_eoa_wei(U256::from(1_000_000_000_000_000_000u64));
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x42),
            from: LEADER,
            to: Some(Address::repeat_byte(0x77)),
            value: U256::from(100_000_000_000_000_000u128),
            input: Bytes::from(vec![0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0]),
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
        assert!(rows[0].signed.is_none());
        assert_eq!(pool.nonce(0), 7);
    }

    #[test]
    fn patched_copy_toggle_on_signs_forward() {
        use crate::encode::forwardCall;
        use crate::sign::{set_base_fee_wei, set_eoa_wei, FEE_FLOOR_WEI};
        use crate::wallets::{Wallet, WalletPool};
        use alloy::consensus::{Transaction, TxEnvelope};
        use alloy::eips::eip2718::Decodable2718;
        use alloy::signers::local::PrivateKeySigner;
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.size_by_asset
            .insert(WETH, U256::from(100_000_000_000_000u128));
        roster.upsert(LEADER, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        state.patched_copy = true;
        let mut idx = WarmIndex::default();
        let signer: PrivateKeySigner =
            "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"
                .parse()
                .unwrap();
        let mut pool = WalletPool::new(vec![Wallet::seeded(
            signer.address(),
            Address::repeat_byte(0x51),
            7,
            HashMap::from([(WETH, U256::MAX)]),
        )]);
        let signers = HashMap::from([(signer.address(), signer)]);
        set_base_fee_wei(FEE_FLOOR_WEI);
        set_eoa_wei(U256::from(1_000_000_000_000_000_000u64));
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x43),
            from: LEADER,
            to: Some(Address::repeat_byte(0x77)),
            value: U256::from(100_000_000_000_000_000u128),
            input: Bytes::from(vec![0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0]),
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
        let raw = rows[0].signed.as_ref().expect("signed");
        let env = TxEnvelope::decode_2718(&mut raw.as_slice()).unwrap();
        assert_eq!(env.to().into_to(), Some(Address::repeat_byte(0x51)));
        assert!(env.value().is_zero());
        forwardCall::abi_decode(&env.input(), true).unwrap();
        assert_eq!(pool.nonce(0), 7, "shadow rolls back");
    }

    #[test]
    fn warmup_recovers_the_golden_sender() {
        warmup();
        let tx = recover_one(include_bytes!("../testdata/signed_tx.bin")).unwrap();
        assert_eq!(tx.from, GOLDEN);
    }

    #[test]
    fn partial_disabled_does_not_would_fire() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(LEADER, LeaderCfg::default());
        assert!(!LeaderCfg::default().partial_enabled);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let token = Address::repeat_byte(0x43);
        idx.insert_pons_curve(Address::repeat_byte(0x42), token);

        let mut input = GMGN_SWAP.to_vec();
        input.extend_from_slice(&[0u8; 60]);
        input[5..25].copy_from_slice(token.as_slice());
        let tx = RecoveredTx {
            tx_hash: B256::repeat_byte(0x07),
            from: LEADER,
            to: Some(GMGN_ROUTER),
            value: U256::from(1),
            input: Bytes::from(input),
        };

        let rows = detect_txs(
            &[tx],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].tier, "partial");
        assert_eq!(rows[0].decision, "Skip(PartialDisabled)");
        assert_ne!(rows[0].decision, "WouldFire");
    }

    #[test]
    fn catchup_exact_then_live_same_token_is_already_held() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(LEADER, LeaderCfg::default());
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();

        let catchup_rows = detect_txs(
            &[gmgn_leader_buy(0x21)],
            true,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );
        assert_eq!(catchup_rows.len(), 1);
        assert_eq!(catchup_rows[0].tier, "exact");
        assert_eq!(catchup_rows[0].decision, "Skip(Catchup)");

        let live_rows = detect_txs(
            &[gmgn_leader_buy(0x22)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );
        assert_eq!(live_rows.len(), 1);
        assert_eq!(live_rows[0].decision, "WouldFire");
        assert_ne!(live_rows[0].decision, "Skip(AlreadyHeld)");
    }

    #[test]
    fn paused_exact_then_unpaused_same_token_is_already_held() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(LEADER, LeaderCfg::default());
        let mut state = DeskState::new();
        state.paused = true;
        let mut idx = WarmIndex::default();

        let paused_rows = detect_txs(
            &[gmgn_leader_buy(0x31)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );
        assert_eq!(paused_rows.len(), 1);
        assert_eq!(paused_rows[0].tier, "exact");
        assert_eq!(paused_rows[0].decision, "Skip(Paused)");

        state.paused = false;
        let live_rows = detect_txs(
            &[gmgn_leader_buy(0x32)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );
        assert_eq!(live_rows.len(), 1);
        assert_eq!(live_rows[0].decision, "WouldFire");
        assert_ne!(live_rows[0].decision, "Skip(AlreadyHeld)");
    }

    #[test]
    fn empty_roster_exact_does_not_enroll_via_note_token() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();

        let rows = detect_txs(
            &[gmgn_leader_buy(0x41)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].tier, "exact");
        assert_eq!(rows[0].decision, "Skip(NotRoster)");
        assert!(roster.get(LEADER).is_none());
        assert!(state.seen.is_empty());
    }

    #[test]
    fn e492_leader_buy_would_fire_when_unpaused() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let leader = address!("2a16E2aAA49774d4446b1B5732872CF932396b00");
        roster.upsert(leader, LeaderCfg::default());
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x42),
            from: leader,
            to: Some(crate::e492::E492_ROUTER),
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_x17z.bin")),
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
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].venue, Some(VenueId::E492));
        assert_eq!(rows[0].tier, "exact");
        assert_eq!(rows[0].decision, "WouldFire");
        assert!(rows[0].phase2_ok);
    }

    #[test]
    fn e492_value_zero_is_not_leader_sell() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let leader = address!("2a16E2aAA49774d4446b1B5732872CF932396b00");
        roster.upsert(leader, LeaderCfg::default());
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x43),
            from: leader,
            to: Some(crate::e492::E492_ROUTER),
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_x17z.bin")),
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
        assert_ne!(rows[0].decision, "Skip(LeaderSell)");
        assert_eq!(rows[0].decision, "WouldFire");
    }

    const E492_LEADER: Address = address!("2a16E2aAA49774d4446b1B5732872CF932396b00");
    const ELON_MEME: Address = address!("38c4d77938821037D3A42C7Da0519ee5A9158cAD");

    fn e492_partial_tx(leader: Address, token: Address, hash_byte: u8) -> RecoveredTx {
        let mut input = GMGN_SWAP.to_vec();
        input.extend_from_slice(&[0u8; 60]);
        input[5..25].copy_from_slice(token.as_slice());
        RecoveredTx {
            tx_hash: B256::repeat_byte(hash_byte),
            from: leader,
            to: Some(E492_ROUTER),
            value: U256::from(1),
            input: Bytes::from(input),
        }
    }

    fn e492_sell_tx(leader: Address, meme: Address, hash_byte: u8) -> RecoveredTx {
        let command = SwapCommand {
            commandType: 2,
            currency0: meme,
            currency1: USDG,
            payer: Address::ZERO,
            fee: 3000.try_into().unwrap(),
            tickSpacing: 60.try_into().unwrap(),
            hooks: Address::ZERO,
            hookData: Default::default(),
            poolManager: Address::ZERO,
            salt: Default::default(),
        };
        let input = Bytes::from(
            swapCall {
                commands: vec![command],
                recipient: Address::ZERO,
                amountIn: U256::from(1),
                amountOutMin: U256::from(1),
                deadline: U256::from(1),
            }
            .abi_encode(),
        );
        RecoveredTx {
            tx_hash: B256::repeat_byte(hash_byte),
            from: leader,
            to: Some(E492_ROUTER),
            value: U256::ZERO,
            input,
        }
    }

    fn mirror_sell_position() -> Position {
        Position {
            token: ELON_MEME,
            amount: U256::from(100),
            funding_asset: USDG,
            route: Route::Uniswap(vec![]),
            venue: VenueId::E492,
            leader: E492_LEADER,
            exit_mode: ExitMode::MirrorSell,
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

    fn exit_detect_setup(exit_mode: ExitMode) -> (Roster, OpenBook, InventoryBook, Vec<EngineCmd>) {
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = exit_mode;
        roster.upsert(E492_LEADER, cfg);
        let mut pos = mirror_sell_position();
        pos.exit_mode = exit_mode;
        let open = OpenBook {
            positions: vec![pos],
        };
        (roster, open, InventoryBook::default(), Vec::new())
    }

    #[test]
    fn occupied_by_other_blocks_cross_leader() {
        let other = Address::repeat_byte(0xdd);
        let (_, mut open, _, _) = exit_detect_setup(ExitMode::MirrorProportion);
        open.positions[0].leader = other;
        open.positions[0].token = ELON_MEME;
        open.positions[0].our_hash = Some(B256::repeat_byte(0x11));
        assert!(open.occupied_by_other(ELON_MEME, E492_LEADER));
        assert!(!open.occupied_by_other(ELON_MEME, other));
    }

    #[test]
    fn occupied_by_other_false_when_flat() {
        let open = OpenBook::default();
        assert!(!open.occupied_by_other(ELON_MEME, E492_LEADER));
    }

    #[test]
    fn occupied_by_other_zero_token_is_not_identity() {
        let (_, mut open, _, _) = exit_detect_setup(ExitMode::Timer);
        open.positions[0].token = Address::ZERO;
        open.positions[0].our_hash = Some(B256::repeat_byte(0x11));
        open.positions[0].amount = U256::from(1);
        assert!(!open.occupied_by_other(Address::ZERO, E492_LEADER));
        assert!(open
            .matching(open.positions[0].leader, Address::ZERO)
            .is_none());
    }

    fn unindexed_pons_buy(leader: Address, hash_byte: u8) -> RecoveredTx {
        unindexed_pons_buy_to(leader, hash_byte, CURVE)
    }

    fn unindexed_pons_buy_to(leader: Address, hash_byte: u8, curve: Address) -> RecoveredTx {
        RecoveredTx {
            tx_hash: B256::repeat_byte(hash_byte),
            from: leader,
            to: Some(curve),
            value: U256::from(123u64),
            input: Bytes::from(
                buyCall {
                    quoteIn: U256::from(123u64),
                    minTokensOut: U256::from(456u64),
                    recipient: leader,
                }
                .abi_encode(),
            ),
        }
    }

    #[test]
    fn unindexed_pons_buy_is_exact_not_patched() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.size_by_asset.insert(Address::ZERO, U256::from(100u64));
        cfg.size_by_asset.insert(WETH, U256::from(100u64));
        roster.upsert(FROM, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let rows = detect_txs(
            &[unindexed_pons_buy(FROM, 0x21)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].venue, Some(VenueId::Pons));
        assert_eq!(rows[0].tier, "exact");
        assert_eq!(rows[0].token, Some(CURVE));
        assert_ne!(rows[0].venue, Some(VenueId::Patched));
    }

    #[test]
    fn packed_unindexed_pons_buy_is_single() {
        use crate::encode::{with_caps, SwapperCaps};
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let size = U256::from(100u64);
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::Packed;
        cfg.size_by_asset.insert(Address::ZERO, size);
        cfg.size_by_asset.insert(WETH, size);
        roster.upsert(FROM, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(Address::ZERO, U256::from(1_000_000_000u64));
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let on = SwapperCaps {
            pons_curve: true,
            resolve: true,
        };
        let (decision, venue, exit, signed, sell, claim) = with_caps(on, || {
            let mut exit = ExitCtx {
                open: &mut open,
                inventory: &mut inventory,
                queued: &mut queued,
            };
            let fire = FireHook {
                pool: &mut pool,
                signers: &signers,
                arm: true,
                contested: None,
                packed_out: None,
            };
            let rows = detect_txs(
                &[unindexed_pons_buy(FROM, 0x22)],
                false,
                &mut roster,
                &mut state,
                &mut idx,
                &venues,
                Some(fire),
                Some(&mut exit),
                None,
            );
            (
                rows[0].decision.clone(),
                rows[0].venue,
                rows[0].exit.clone(),
                rows[0].signed.is_some(),
                rows[0].signed_sell.is_some(),
                rows[0].claim_index,
            )
        });
        assert_eq!(decision, "WouldFire");
        assert_eq!(venue, Some(VenueId::Pons));
        assert_ne!(exit.as_deref(), Some("Packed"));
        assert!(signed);
        assert!(!sell);
        pool.rollback(claim.expect("claim"));
    }

    #[test]
    fn two_unindexed_pons_curves_both_fire() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.size_by_asset.insert(Address::ZERO, U256::from(100u64));
        cfg.size_by_asset.insert(WETH, U256::from(100u64));
        roster.upsert(FROM, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let curve2 = Address::repeat_byte(0x43);
        let first = detect_txs(
            &[unindexed_pons_buy(FROM, 0x21)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );
        let second = detect_txs(
            &[unindexed_pons_buy_to(FROM, 0x23, curve2)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );
        assert_eq!(first[0].decision, "WouldFire");
        assert_eq!(first[0].token, Some(CURVE));
        assert_eq!(second[0].decision, "WouldFire");
        assert_eq!(second[0].token, Some(curve2));
        assert_ne!(first[0].token, second[0].token);
    }

    #[test]
    fn matching_curve_finds_restamped_mint() {
        let mint = Address::repeat_byte(0x44);
        let other = Address::repeat_byte(0x99);
        let mut open = OpenBook::default();
        let mut pos = mirror_sell_position();
        pos.leader = FROM;
        pos.token = mint;
        pos.route = Route::Direct {
            to: CURVE,
            selector: [0x59, 0xa8, 0x7b, 0xc1],
        };
        pos.venue = VenueId::Pons;
        pos.our_hash = Some(B256::repeat_byte(0x11));
        pos.amount = U256::from(1);
        open.positions.push(pos);
        assert!(open.matching(FROM, CURVE).is_some());
        assert!(open.matching(FROM, mint).is_some());
        assert!(open.occupied_by_other(CURVE, other));
        assert!(open.occupied_by_other(mint, other));
        assert!(!open.occupied_by_other(CURVE, FROM));
    }

    #[test]
    fn exact_sell_mirrorsell_tapes_dump_and_keeps_leader_sell_skip() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) =
            exit_detect_setup(ExitMode::MirrorSell);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![e492_sell_tx(E492_LEADER, ELON_MEME, 0x61)];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "Skip(LeaderSell)");
        assert_eq!(rows[0].exit.as_deref(), Some("Dump"));
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn exact_sell_unfilled_proportion_tapes_pending_not_ignore() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) =
            exit_detect_setup(ExitMode::MirrorProportion);
        open.positions[0].amount = U256::ZERO;
        open.positions[0].fill_known = false;
        inventory.correct_received(E492_LEADER, ELON_MEME, U256::from(100));
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![e492_sell_tx(E492_LEADER, ELON_MEME, 0x65)];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(LeaderSell)");
        assert!(
            rows[0]
                .exit
                .as_deref()
                .is_some_and(|e| e.contains("PendingFraction")),
            "pre-fill sell must store a fraction, not Ignore: {:?}",
            rows[0].exit
        );
        assert!(open.positions[0].pending.is_some());
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn exact_sell_filled_proportion_tapes_slice_on_fire_path() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) =
            exit_detect_setup(ExitMode::MirrorProportion);
        inventory.correct_received(E492_LEADER, ELON_MEME, U256::from(100));
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![e492_sell_tx(E492_LEADER, ELON_MEME, 0x66)];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(LeaderSell)");
        assert!(
            rows[0]
                .exit
                .as_deref()
                .is_some_and(|e| e.contains("Slice") || e == "Dump"),
            "filled bag must size on the fire path: {:?}",
            rows[0].exit
        );
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn live_partial_matching_position_enqueues_tier2() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) =
            exit_detect_setup(ExitMode::MirrorSell);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        idx.insert_pons_curve(CURVE, ELON_MEME);
        let txs = vec![e492_partial_tx(E492_LEADER, ELON_MEME, 0x64)];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].tier, "partial");
        assert_eq!(rows[0].exit.as_deref(), Some("EnqueueTier2"));
        assert_eq!(queued, vec![EngineCmd::ApplyExit(ExitAction::EnqueueTier2)]);
        assert!(!open.positions[0].claimed);
        assert_ne!(rows[0].decision, "WouldFire");
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn catchup_partial_matching_position_tapes_manual_not_queue() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) =
            exit_detect_setup(ExitMode::MirrorSell);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        idx.insert_pons_curve(CURVE, ELON_MEME);
        let txs = vec![e492_partial_tx(E492_LEADER, ELON_MEME, 0x65)];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            true,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].tier, "partial");
        assert_eq!(rows[0].exit.as_deref(), Some("ManualCatchup"));
        assert!(queued.is_empty());
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn paused_catchup_exact_buy_matching_position_tapes_no_exit() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) =
            exit_detect_setup(ExitMode::MirrorSell);
        let mut state = DeskState::new();
        state.paused = true;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x67),
            from: E492_LEADER,
            to: Some(E492_ROUTER),
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
        }];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            true,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].tier, "exact");
        assert_eq!(rows[0].decision, "Skip(Paused)");
        assert!(rows[0].exit.is_none());
        assert!(queued.is_empty());
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn paused_catchup_exact_sell_tapes_manual_not_dump() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) =
            exit_detect_setup(ExitMode::MirrorSell);
        let mut state = DeskState::new();
        state.paused = true;
        let mut idx = WarmIndex::default();
        let txs = vec![e492_sell_tx(E492_LEADER, ELON_MEME, 0x66)];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            true,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "Skip(Paused)");
        assert_eq!(rows[0].exit.as_deref(), Some("ManualCatchup"));
        assert!(queued.is_empty());
        assert!(!rows[0].exit.as_deref().unwrap().contains("Dump"));
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn catchup_exact_sell_tapes_manual_not_dump() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) =
            exit_detect_setup(ExitMode::MirrorSell);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![e492_sell_tx(E492_LEADER, ELON_MEME, 0x62)];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            true,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert!(rows[0].exit.as_deref().unwrap().contains("ManualCatchup"));
        assert!(!rows[0].exit.as_deref().unwrap().contains("Dump"));
    }

    #[test]
    fn catchup_exact_sell_not_roster_still_tapes_manual_with_open_position() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut open = OpenBook {
            positions: vec![mirror_sell_position()],
        };
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![e492_sell_tx(E492_LEADER, ELON_MEME, 0x68)];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            true,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "Skip(NotRoster)");
        assert_eq!(rows[0].exit.as_deref(), Some("ManualCatchup"));
    }

    #[test]
    fn timer_position_tapes_no_exit() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) = exit_detect_setup(ExitMode::Timer);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![e492_sell_tx(E492_LEADER, ELON_MEME, 0x63)];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "Skip(LeaderSell)");
        assert!(rows[0].exit.is_none());
    }

    const ANVIL_0: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
    const SWAPPER: Address = address!("0000000000000000000000000000000000000051");

    fn anvil_signer() -> alloy::signers::local::PrivateKeySigner {
        ANVIL_0.parse().unwrap()
    }

    fn pool_for(
        funding: Address,
        balance: U256,
    ) -> (
        WalletPool,
        alloy::signers::local::PrivateKeySigner,
        HashMap<Address, alloy::signers::local::PrivateKeySigner>,
    ) {
        use crate::wallets::Wallet;
        let signer = anvil_signer();
        let pool = WalletPool::new(vec![Wallet::seeded(
            signer.address(),
            SWAPPER,
            7,
            HashMap::from([(funding, balance)]),
        )]);
        let signers = HashMap::from([(signer.address(), anvil_signer())]);
        crate::sign::set_base_fee_wei(crate::sign::FEE_FLOOR_WEI);
        crate::sign::set_eoa_wei(U256::from(1_000_000_000_000_000_000u64));
        (pool, signer, signers)
    }

    fn roster_sized(leader: Address, asset: Address, size: U256) -> Roster {
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.size_by_asset.insert(asset, size);
        roster.upsert(leader, cfg);
        roster
    }

    fn e492_elon_buy(hash_byte: u8) -> RecoveredTx {
        RecoveredTx {
            tx_hash: B256::repeat_byte(hash_byte),
            from: E492_LEADER,
            to: Some(E492_ROUTER),
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
        }
    }

    fn elon_buy_route() -> Route {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: E492_LEADER,
            to: E492_ROUTER,
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
        };
        match crate::e492::E492Venue.decode(&tx, &WarmIndex::default()) {
            Decoded::Exact(t) => t.route,
            other => panic!("elon buy must be Exact, got {other:?}"),
        }
    }

    fn fire_mirror_or_timer_sell(reserved: bool) -> (Vec<TapeRow>, OpenBook) {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) =
            exit_detect_setup(ExitMode::MirrorOrTimer);
        open.positions[0].route = elon_buy_route();
        open.positions[0].funding_asset = USDG;
        open.positions[0].fill_known = true;
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let _guard = crate::fire::lock_approvals();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        crate::fire::note_approved(ELON_MEME);
        if reserved {
            pool.reserve(0).expect("send slot busy");
        }
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_sell_tx(E492_LEADER, ELON_MEME, 0x81)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        (rows, open)
    }

    #[test]
    fn mirror_or_timer_leader_sell_signs_dump() {
        let (rows, open) = fire_mirror_or_timer_sell(false);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "Skip(LeaderSell)");
        assert_eq!(rows[0].exit.as_deref(), Some("Dump"));
        assert!(
            rows[0].signed.is_some(),
            "first leader sell must POST a dump"
        );
        assert!(open.positions[0].claimed);
    }

    #[test]
    fn mirror_or_timer_dump_inflight_sets_claimed_without_sold() {
        let (rows, open) = fire_mirror_or_timer_sell(true);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "Skip(InFlight)");
        assert!(rows[0].signed.is_none());
        let p = &open.positions[0];
        assert!(p.claimed, "Dump InFlight defers to sidecar via claimed");
        assert!(p.sold.is_zero());
        assert!(p.pending.is_none());
        assert_eq!(
            crate::reconcile::pending_exit_after_fill(p)
                .map(|e| matches!(e, crate::reconcile::PendingExit::Dump { .. })),
            Some(true)
        );
    }

    fn fire_mirror_proportion_sell(
        reserved: bool,
        leader_inventory: U256,
        sold: U256,
    ) -> (Vec<TapeRow>, OpenBook) {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) =
            exit_detect_setup(ExitMode::MirrorProportion);
        open.positions[0].route = elon_buy_route();
        open.positions[0].funding_asset = USDG;
        open.positions[0].fill_known = true;
        open.positions[0].sold = sold;
        inventory.correct_received(E492_LEADER, ELON_MEME, leader_inventory);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        if reserved {
            pool.reserve(0).expect("send slot busy");
        }
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_sell_tx(E492_LEADER, ELON_MEME, 0x82)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        (rows, open)
    }

    #[test]
    fn mirror_proportion_mid_slice_inflight_does_not_set_claimed() {
        let (rows, open) = fire_mirror_proportion_sell(true, U256::from(100), U256::ZERO);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "Skip(InFlight)");
        assert!(rows[0].signed.is_none());
        let p = &open.positions[0];
        assert!(!p.claimed, "mid-slice InFlight must not claim the bag");
        assert!(p.sold.is_zero());
        assert!(
            !matches!(
                crate::reconcile::pending_exit_after_fill(p),
                Some(crate::reconcile::PendingExit::Dump { .. })
            ),
            "unclaimed proportion with sold=0 must not schedule sidecar Dump"
        );
    }

    #[test]
    fn unapproved_proportion_sell_keeps_the_slice_for_after_approve() {
        let _guard = crate::fire::lock_approvals();
        crate::fire::clear_approved_for_test();
        let (rows, open) = fire_mirror_proportion_sell(false, U256::from(100), U256::ZERO);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "Skip(InFlight)");
        assert!(rows[0].signed.is_none());
        let p = &open.positions[0];
        assert!(!p.claimed);
        assert!(p.sold.is_zero());
        assert!(
            matches!(
                crate::reconcile::pending_exit_after_fill(p),
                Some(crate::reconcile::PendingExit::Slice { .. })
            ),
            "the owed slice is sent once the approve lands"
        );
        crate::fire::clear_approved_for_test();
    }

    #[test]
    fn mirror_proportion_exhausted_slice_inflight_sets_claimed_for_sidecar_dump() {
        // Leader holds 1 and sells 1 → slice is the whole bag (exhausted).
        let (rows, open) = fire_mirror_proportion_sell(true, U256::from(1), U256::ZERO);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "Skip(InFlight)");
        assert!(rows[0].signed.is_none());
        let p = &open.positions[0];
        assert!(
            p.claimed,
            "last-slice InFlight defers to sidecar via claimed"
        );
        assert!(p.sold.is_zero());
        assert_eq!(
            crate::reconcile::pending_exit_after_fill(p)
                .map(|e| matches!(e, crate::reconcile::PendingExit::Dump { .. })),
            Some(true)
        );
    }

    #[test]
    fn detect_arm_false_rolls_back_and_still_tapes_signed() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = roster_sized(E492_LEADER, USDG, U256::from(100_000_000u64));
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: false,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x71)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "WouldFire");
        assert!(rows[0].signed.as_ref().is_some_and(|s| !s.is_empty()));
        assert!(rows[0].claim_index.is_none());
        assert!(pool.claim(USDG, U256::from(1)).is_some());
        assert!(open.positions.is_empty());
    }

    #[test]
    fn other_leader_open_token_skips_already_held() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = roster_sized(E492_LEADER, USDG, U256::from(100_000_000u64));
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut other = mirror_sell_position();
        other.leader = LEADER;
        other.token = ELON_MEME;
        other.our_hash = Some(B256::repeat_byte(0x22));
        let mut open = OpenBook {
            positions: vec![other],
        };
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x72)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(AlreadyHeld)");
        assert!(rows[0].signed.is_none());
        assert!(!pool.reserved(0));
    }

    #[test]
    fn detect_arm_true_reserves_and_opens_position() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = roster_sized(E492_LEADER, USDG, U256::from(100_000_000u64));
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x72)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].claim_index, Some(0));
        let signed = rows[0].signed.as_ref().expect("signed");
        let expected_hash = recover_one(signed).expect("recover").tx_hash;
        assert_eq!(rows[0].our_hash, Some(expected_hash));
        assert!(pool.claim(USDG, U256::from(1)).is_none());
        assert_eq!(open.positions.len(), 1);
        assert!(!open.positions[0].fill_known);
        assert_eq!(open.positions[0].our_hash, rows[0].our_hash);
        pool.rollback(0);
    }

    fn e492_bin_buy(bin: &[u8], hash_byte: u8) -> RecoveredTx {
        RecoveredTx {
            tx_hash: B256::repeat_byte(hash_byte),
            from: E492_LEADER,
            to: Some(E492_ROUTER),
            value: U256::ZERO,
            input: Bytes::copy_from_slice(bin),
        }
    }

    #[test]
    fn second_first_buy_after_commit_is_would_fire() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = roster_sized(E492_LEADER, USDG, U256::from(100_000_000u64));
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let first = detect_txs(
            &[e492_bin_buy(
                include_bytes!("../testdata/e492_elon.bin"),
                0x71,
            )],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(first[0].decision, "WouldFire");
        pool.commit(first[0].claim_index.expect("claim"));
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let second = detect_txs(
            &[e492_bin_buy(
                include_bytes!("../testdata/e492_x17z.bin"),
                0x72,
            )],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(second[0].decision, "WouldFire", "{:?}", second[0].decision);
        assert!(second[0].signed.is_some());
        assert_ne!(first[0].token, second[0].token);
        pool.rollback(second[0].claim_index.expect("claim"));
    }

    #[test]
    fn skip_no_wallet_does_not_poison_seen_tokens() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = roster_sized(E492_LEADER, USDG, U256::from(100_000_000u64));
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut poor, _, signers) = pool_for(USDG, U256::from(1u64));
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let fire = FireHook {
            pool: &mut poor,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let miss = detect_txs(
            &[e492_elon_buy(0x73)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(miss[0].decision, "Skip(NoWallet)");
        let (mut rich, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let fire = FireHook {
            pool: &mut rich,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let retry = detect_txs(
            &[e492_elon_buy(0x74)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(retry[0].decision, "WouldFire", "{:?}", retry[0].decision);
        rich.rollback(retry[0].claim_index.expect("claim"));
    }

    #[test]
    fn mirror_or_timer_buy_copies_tp_bps_and_cost() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let size = U256::from(100_000_000u64);
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorOrTimer;
        cfg.hold_secs = 480;
        cfg.tp_bps = Some(3000);
        cfg.sl_bps = Some(5000);
        cfg.size_by_asset.insert(USDG, size);
        roster.upsert(E492_LEADER, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x91)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "WouldFire", "{:?}", rows[0].decision);
        let pos = open.matching(E492_LEADER, ELON_MEME).unwrap();
        assert_eq!(pos.exit_mode, ExitMode::MirrorOrTimer);
        assert_eq!(pos.cost, size);
        assert_eq!(pos.tp_bps, Some(3000));
        assert_eq!(pos.sl_bps, Some(5000));
        assert_eq!(pos.hold_secs, 480);
        pool.rollback(rows[0].claim_index.expect("claim"));
    }

    #[test]
    fn fire_path_hashes_via_signed_hash_not_recover_one() {
        let src = include_str!("detect.rs");
        let prod = src.split("#[cfg(test)]").next().expect("prod");
        assert!(prod.contains("signed_hash"));
        assert!(
            !prod.contains("recover_one"),
            "fire path must not ECDSA-recover our own signed tx"
        );
    }

    #[test]
    fn packed_would_fire_signs_sell_and_sets_pending_exit() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let size = U256::from(100_000_000u64);
        let mut roster = roster_sized(E492_LEADER, USDG, size);
        roster.upsert(E492_LEADER, {
            let mut cfg = LeaderCfg::default();
            cfg.exit_mode = ExitMode::Packed;
            cfg.size_by_asset.insert(USDG, size);
            cfg
        });
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x81)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].exit.as_deref(), Some("Packed"));
        assert!(rows[0].signed.is_some());
        assert!(rows[0].signed_sell.as_ref().is_some_and(|s| !s.is_empty()));
        assert_ne!(rows[0].our_hash, rows[0].sell_hash);
        let pos = open.matching(E492_LEADER, ELON_MEME).unwrap();
        assert_eq!(pos.exit_mode, ExitMode::Packed);
        assert_eq!(pos.pending_exit, rows[0].sell_hash);
        assert!(pos.pending_exit_close);
        assert_eq!(pos.amount, size);
        assert_eq!(pos.cost, size);
        assert_eq!(pos.sell_after_blocks, None);
        assert!(pos.delayed_sell.is_none());

        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x82)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(AlreadyHeld)");
        assert!(rows[0].signed_sell.is_none());
    }

    /// Stage bench for the live fire path (spec §3). Ignored: run by hand in release
    /// mode, `cargo test --release --lib bench_ -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_fire_path_stages() {
        use crate::feed::collect_signed_payloads;
        use crate::recover::{recover_claimed, split_claimed};
        use std::time::Instant;
        const N: usize = 500;
        let payloads = collect_signed_payloads(include_bytes!("../testdata/l2_batch.bin"));
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let size = U256::from(100_000_000u64);
        let mut peek = Vec::with_capacity(N);
        let mut recover = Vec::with_capacity(N);
        let mut detect = Vec::with_capacity(N);
        let mut hand_off = Vec::with_capacity(N);
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(8);
        for i in 0..N {
            let t = Instant::now();
            let (claimed, _leftover) = split_claimed(&payloads, &|_, _| true);
            peek.push(t.elapsed().as_nanos() as u64);
            assert!(!claimed.is_empty());

            let one = [claimed[0]];
            let t = Instant::now();
            let rec = recover_claimed(&one);
            recover.push(t.elapsed().as_nanos() as u64);
            assert_eq!(rec.len(), 1);

            // Fresh desk per iteration so every pass takes the WouldFire branch
            // (a held token would be Skip(AlreadyHeld), a claimed wallet NoWallet).
            let mut roster = roster_sized(E492_LEADER, USDG, size);
            let mut state = DeskState::new();
            state.paused = false;
            let mut idx = WarmIndex::default();
            let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
            let mut open = OpenBook::default();
            let mut inventory = InventoryBook::default();
            let mut queued = Vec::new();
            let mut exit = ExitCtx {
                open: &mut open,
                inventory: &mut inventory,
                queued: &mut queued,
            };
            let fire = FireHook {
                pool: &mut pool,
                signers: &signers,
                arm: true,
                contested: None,
                packed_out: None,
            };
            let leader_tx = e492_elon_buy((i % 256) as u8);
            let t = Instant::now();
            let rows = detect_txs(
                &[leader_tx],
                false,
                &mut roster,
                &mut state,
                &mut idx,
                &venues,
                Some(fire),
                Some(&mut exit),
                None,
            );
            detect.push(t.elapsed().as_nanos() as u64);
            assert_eq!(rows[0].decision, "WouldFire", "bench must measure a fire");
            let raw = rows[0].signed.clone().expect("signed raw");

            let t = Instant::now();
            tx.try_send(raw).expect("channel has room");
            hand_off.push(t.elapsed().as_nanos() as u64);
            let _ = rx.try_recv();
        }
        println!(
            "bench_fire_path_stages n={N} payloads_per_block={}",
            payloads.len()
        );
        crate::bench_fire::report("split_claimed (every payload)", &mut peek);
        crate::bench_fire::report("recover_claimed (1 tx, serial arm)", &mut recover);
        crate::bench_fire::report("detect_txs WouldFire (decode+encode+sign)", &mut detect);
        crate::bench_fire::report("hand_off try_send", &mut hand_off);
    }

    #[test]
    fn packed_sell_after_blocks_stashes_delayed_sell() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let size = U256::from(100_000_000u64);
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::Packed;
        cfg.sell_after_blocks = Some(2);
        cfg.size_by_asset.insert(USDG, size);
        roster.upsert(E492_LEADER, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x83)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            Some(50),
        );
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].exit.as_deref(), Some("Packed"));
        assert!(rows[0].signed_sell.as_ref().is_some_and(|s| !s.is_empty()));
        let pos = open.matching(E492_LEADER, ELON_MEME).unwrap();
        assert_eq!(pos.sell_after_blocks, Some(2));
        assert_eq!(pos.leader_block, Some(50));
        assert_eq!(pos.delayed_sell.as_ref(), rows[0].signed_sell.as_ref());
        assert!(!crate::curve::delayed_packed_due(pos, 51));
        assert!(crate::curve::delayed_packed_due(pos, 52));
        pool.rollback_pair(rows[0].claim_index.expect("claim"));
    }

    #[test]
    fn detect_arm_true_on_catchup_still_rolls_back() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = roster_sized(E492_LEADER, USDG, U256::from(100_000_000u64));
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x73)],
            true,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_ne!(rows[0].decision, "WouldFire");
        assert!(rows[0].claim_index.is_none());
        assert!(pool.claim(USDG, U256::from(1)).is_some());
        assert!(open.positions.is_empty());
    }

    fn arm_would_fire_at_block(block_number: Option<u64>) -> (OpenBook, B256, DeskState) {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = roster_sized(E492_LEADER, USDG, U256::from(100_000_000u64));
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _signer, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x81)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            block_number,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(
            rows[0].leader_seq, block_number,
            "WouldFire must carry this frame's sequence so feed_lag can be taped"
        );
        let our_hash = rows[0].our_hash.expect("our_hash");
        pool.rollback(0);
        (open, our_hash, state)
    }

    #[test]
    fn our_hash_on_later_block_tapes_entry_delta_plus_one() {
        let (mut open, our_hash, mut state) = arm_would_fire_at_block(Some(100));
        assert_eq!(open.positions[0].leader_block, Some(100));

        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = roster_sized(E492_LEADER, USDG, U256::from(100_000_000u64));
        let mut idx = WarmIndex::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let our_tx = RecoveredTx {
            tx_hash: our_hash,
            from: anvil_signer().address(),
            to: Some(SWAPPER),
            value: U256::ZERO,
            input: Bytes::new(),
        };
        let rows = detect_txs(
            &[our_tx],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            Some(101),
        );
        assert_eq!(rows.last().unwrap().decision, "OurFill");
        assert_eq!(rows.last().unwrap().entry_delta, Some(1));
        assert_eq!(rows.last().unwrap().venue, Some(VenueId::E492));
        assert_eq!(rows.last().unwrap().token, Some(open.positions[0].token));
        assert_eq!(rows.last().unwrap().leader, open.positions[0].leader);
        assert_eq!(open.positions[0].entry_delta, Some(1));
        assert!(open.positions[0].seen_at.is_some());
    }

    #[test]
    fn our_fill_does_not_would_fire() {
        let (mut open, our_hash, mut state) = arm_would_fire_at_block(Some(100));

        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = roster_sized(E492_LEADER, USDG, U256::from(100_000_000u64));
        let mut idx = WarmIndex::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let our_tx = RecoveredTx {
            tx_hash: our_hash,
            from: anvil_signer().address(),
            to: Some(SWAPPER),
            value: U256::ZERO,
            input: Bytes::new(),
        };
        let rows = detect_txs(
            &[our_tx],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            Some(101),
        );
        assert!(!rows.iter().any(|r| r.decision == "WouldFire"));
    }

    #[test]
    fn unknown_proxy_same_selector_is_unknown_miss() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let leader = address!("2a16E2aAA49774d4446b1B5732872CF932396b00");
        roster.upsert(leader, LeaderCfg::default());
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x44),
            from: leader,
            to: Some(Address::repeat_byte(0xee)),
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_x17z.bin")),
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
        assert_eq!(rows[0].venue, None);
        assert_eq!(rows[0].decision, "Skip(Unknown)");
        assert_eq!(state.seen.len(), 1);
    }

    #[test]
    fn non_roster_tx_is_not_inserted_into_seen() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let tx = RecoveredTx {
            tx_hash: B256::repeat_byte(0x99),
            from: Address::repeat_byte(0x11),
            to: Some(Address::repeat_byte(0x22)),
            value: U256::ZERO,
            input: Bytes::new(),
        };
        let rows = detect_txs(
            &[tx],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            None,
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "Skip(Unknown)");
        assert!(state.seen.is_empty());
    }

    #[test]
    fn drop_in_flight_clears_matching() {
        let mut pos = mirror_sell_position();
        pos.wallet_index = 3;
        pos.fill_known = false;
        let leader = pos.leader;
        let token = pos.token;
        let mut open = OpenBook {
            positions: vec![pos],
        };
        assert!(open.matching(leader, token).is_some());
        assert!(open.drop_in_flight(3));
        assert!(open.matching(leader, token).is_none());
        assert!(!open.drop_in_flight(3));
    }

    #[test]
    fn clear_pending_fill_drops_only_that_hash() {
        let mut pos = mirror_sell_position();
        let keep = B256::repeat_byte(0x11);
        let drop = B256::repeat_byte(0x22);
        pos.pending_fills = vec![keep, drop];
        let leader = pos.leader;
        let token = pos.token;
        let mut open = OpenBook {
            positions: vec![pos],
        };
        open.clear_pending_fill(leader, token, drop);
        assert_eq!(open.positions[0].pending_fills, vec![keep]);
    }

    #[test]
    fn held_without_reentries_is_already_held() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) = exit_detect_setup(ExitMode::Timer);
        if let Decoded::Exact(t) = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::repeat_byte(0x71),
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        ) {
            open.positions[0].token = t.token;
        }
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x71),
            from: E492_LEADER,
            to: Some(E492_ROUTER),
            value: U256::ZERO,
            input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
        }];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(AlreadyHeld)");
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn held_reentry_add_spends_our_size_not_token_bag() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let our_size = U256::from(500_000u64);
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorProportion;
        cfg.reentries = true;
        cfg.size_by_asset.insert(USDG, our_size);
        roster.upsert(E492_LEADER, cfg);
        let decoded = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::repeat_byte(0x73),
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(trade) = decoded else {
            panic!("exact");
        };
        let mut pos = mirror_sell_position();
        pos.token = trade.token;
        pos.leader = E492_LEADER;
        pos.exit_mode = ExitMode::MirrorProportion;
        pos.amount = U256::from(10).pow(U256::from(20));
        pos.fill_known = true;
        pos.funding_asset = USDG;
        pos.route = trade.route.clone();
        let mut open = OpenBook {
            positions: vec![pos],
        };
        let mut inventory = InventoryBook::default();
        inventory.correct_received(E492_LEADER, trade.token, trade.amount_out_min);
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x73)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].exit.as_deref(), Some("Add"));
        let signed = rows[0].signed.as_ref().expect("signed");
        let rec = recover_one(signed).expect("recover");
        assert!(rec.input.len() >= 4 + 64);
        let amount_in = U256::from_be_slice(&rec.input[36..68]);
        assert_eq!(amount_in, our_size);
        assert_ne!(amount_in, open.positions[0].amount);
        pool.unreserve(0);
    }

    fn held_elon_add_setup(
        max_adds: Option<u32>,
        adds_landed: u32,
    ) -> (
        Roster,
        OpenBook,
        InventoryBook,
        Vec<EngineCmd>,
        crate::wallets::WalletPool,
        std::collections::HashMap<Address, alloy::signers::local::PrivateKeySigner>,
        Address,
    ) {
        let our_size = U256::from(500_000u64);
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorProportion;
        cfg.reentries = true;
        cfg.max_adds = max_adds;
        cfg.size_by_asset.insert(USDG, our_size);
        roster.upsert(E492_LEADER, cfg);
        let decoded = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::repeat_byte(0x73),
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(trade) = decoded else {
            panic!("exact");
        };
        let token = trade.token;
        let mut pos = mirror_sell_position();
        pos.token = token;
        pos.leader = E492_LEADER;
        pos.exit_mode = ExitMode::MirrorProportion;
        pos.amount = U256::from(10).pow(U256::from(20));
        pos.fill_known = true;
        pos.funding_asset = USDG;
        pos.route = trade.route.clone();
        pos.adds_landed = adds_landed;
        let open = OpenBook {
            positions: vec![pos],
        };
        let mut inventory = InventoryBook::default();
        inventory.correct_received(E492_LEADER, token, trade.amount_out_min);
        let (pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        (roster, open, inventory, Vec::new(), pool, signers, token)
    }

    #[test]
    fn held_max_adds_zero_is_add_cap() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued, mut pool, signers, _) =
            held_elon_add_setup(Some(0), 0);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x73)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(AddCap)");
        assert!(rows[0].signed.is_none());
        assert!(open.positions[0].pending_fills.is_empty());
    }

    #[test]
    fn held_max_adds_one_skips_after_landed() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued, mut pool, signers, _) =
            held_elon_add_setup(Some(1), 1);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x73)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(AddCap)");
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn held_max_adds_one_with_zero_landed_still_adds() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued, mut pool, signers, _) =
            held_elon_add_setup(Some(1), 0);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x73)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].exit.as_deref(), Some("Add"));
        assert!(rows[0].signed.is_some());
        pool.unreserve(0);
    }

    #[test]
    fn max_adds_zero_first_buy_not_held_still_would_fire() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorProportion;
        cfg.reentries = true;
        cfg.max_adds = Some(0);
        cfg.size_by_asset.insert(USDG, U256::from(500_000u64));
        roster.upsert(E492_LEADER, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x74)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "WouldFire");
        assert_ne!(rows[0].exit.as_deref(), Some("Add"));
        assert!(rows[0].signed.is_some());
        pool.unreserve(0);
    }

    #[test]
    fn max_adds_does_not_block_leader_sell_dump() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) =
            exit_detect_setup(ExitMode::MirrorSell);
        let mut cfg = roster.get(E492_LEADER).cloned().unwrap();
        cfg.max_adds = Some(0);
        roster.upsert(E492_LEADER, cfg);
        open.positions[0].adds_landed = 3;
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![e492_sell_tx(E492_LEADER, ELON_MEME, 0x61)];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(LeaderSell)");
        assert_eq!(rows[0].exit.as_deref(), Some("Dump"));
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn held_reentry_add_queues_pending_fill_and_keeps_entry_hash() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let our_size = U256::from(500_000u64);
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorProportion;
        cfg.reentries = true;
        cfg.size_by_asset.insert(USDG, our_size);
        roster.upsert(E492_LEADER, cfg);
        let decoded = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::repeat_byte(0x73),
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(trade) = decoded else {
            panic!("exact");
        };
        let entry = B256::repeat_byte(0x11);
        let mut pos = mirror_sell_position();
        pos.token = trade.token;
        pos.leader = E492_LEADER;
        pos.exit_mode = ExitMode::MirrorProportion;
        pos.amount = U256::from(10).pow(U256::from(20));
        pos.fill_known = true;
        pos.funding_asset = USDG;
        pos.route = trade.route.clone();
        pos.our_hash = Some(entry);
        let mut open = OpenBook {
            positions: vec![pos],
        };
        let mut inventory = InventoryBook::default();
        inventory.correct_received(E492_LEADER, trade.token, trade.amount_out_min);
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x73)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].exit.as_deref(), Some("Add"));
        let add_hash = rows[0].our_hash.expect("add hash");
        assert_ne!(add_hash, entry);
        assert_eq!(open.positions[0].our_hash, Some(entry));
        assert_eq!(open.positions[0].pending_fills, vec![add_hash]);
        pool.unreserve(0);
    }

    #[test]
    fn held_add_match_leader_uses_buy_size_not_size_add() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorProportion;
        cfg.reentries = true;
        cfg.size_by_asset.insert(USDG, U256::from(500_000u64));
        cfg.match_leader = true;
        cfg.match_cap_by_asset
            .insert(USDG, U256::from(200_000_000u64));
        roster.upsert(E492_LEADER, cfg);
        let decoded = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::repeat_byte(0x76),
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(trade) = decoded else {
            panic!("exact");
        };
        let mut pos = mirror_sell_position();
        pos.token = trade.token;
        pos.leader = E492_LEADER;
        pos.exit_mode = ExitMode::MirrorProportion;
        pos.amount = U256::from(10).pow(U256::from(20));
        pos.fill_known = true;
        pos.funding_asset = USDG;
        pos.route = trade.route.clone();
        let mut open = OpenBook {
            positions: vec![pos],
        };
        let mut inventory = InventoryBook::default();
        inventory.correct_received(E492_LEADER, trade.token, U256::from(100));
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x76)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].exit.as_deref(), Some("Add"));
        let signed = rows[0].signed.as_ref().expect("signed");
        let rec = recover_one(signed).expect("recover");
        let amount_in = U256::from_be_slice(&rec.input[36..68]);
        assert_eq!(amount_in, trade.amount_in);
        assert_ne!(amount_in, U256::from(500_000u64));
        pool.unreserve(0);
    }

    #[test]
    fn held_add_match_leader_without_cap_skips() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorProportion;
        cfg.reentries = true;
        cfg.size_by_asset.insert(USDG, U256::from(500_000u64));
        cfg.match_leader = true;
        roster.upsert(E492_LEADER, cfg);
        let decoded = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::repeat_byte(0x77),
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(trade) = decoded else {
            panic!("exact");
        };
        let mut pos = mirror_sell_position();
        pos.token = trade.token;
        pos.leader = E492_LEADER;
        pos.exit_mode = ExitMode::MirrorProportion;
        pos.amount = U256::from(10).pow(U256::from(20));
        pos.fill_known = true;
        pos.funding_asset = USDG;
        pos.route = trade.route.clone();
        let mut open = OpenBook {
            positions: vec![pos],
        };
        let mut inventory = InventoryBook::default();
        inventory.correct_received(E492_LEADER, trade.token, U256::from(100));
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x77)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(NoSizeForAsset)");
        assert!(rows[0].signed.is_none());
        assert_eq!(pool.nonce(0), 7);
    }

    #[test]
    fn flatten_then_same_token_is_first_buy_not_already_held() {
        let mut r = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorProportion;
        cfg.reentries = true;
        r.upsert(E492_LEADER, cfg);
        let token = ELON_MEME;
        r.note_token(E492_LEADER, token);
        let mut open = OpenBook {
            positions: vec![mirror_sell_position()],
        };
        open.positions[0].exit_mode = ExitMode::MirrorProportion;
        assert!(open.drop_matching(E492_LEADER, token));
        r.forget_token(E492_LEADER, token);
        assert!(open.matching(E492_LEADER, token).is_none());
        let trade = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::repeat_byte(0x72),
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(t) = trade else {
            panic!("exact");
        };
        assert_eq!(
            crate::roster::decide(&r, &t, false, false),
            Decision::WouldFire
        );
    }

    #[test]
    fn empty_leader_inventory_does_not_dump_our_bag() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let (mut roster, mut open, mut inventory, mut queued) =
            exit_detect_setup(ExitMode::MirrorProportion);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![e492_sell_tx(E492_LEADER, ELON_MEME, 0x69)];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(LeaderSell)");
        assert!(
            rows[0].exit.as_deref().is_some_and(|e| e.contains("Carry")),
            "empty notebook must not dump: {:?}",
            rows[0].exit
        );
        assert!(!rows[0].exit.as_deref().unwrap().contains("Dump"));
        assert!(!open.positions[0].claimed);
        assert!(open.positions[0].sold.is_zero());
        assert!(rows[0].signed.is_none());
    }

    #[test]
    fn buy_when_not_held_resets_stale_inventory() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorProportion;
        cfg.reentries = true;
        roster.upsert(E492_LEADER, cfg);
        let decoded = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::repeat_byte(0x74),
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(trade) = decoded else {
            panic!("exact");
        };
        let mut inventory = InventoryBook::default();
        inventory.correct_received(E492_LEADER, trade.token, U256::from(50));
        inventory.observe_exact(&{
            let mut s = trade.clone();
            s.is_sell = true;
            s.amount_in = U256::from(80);
            s
        });
        assert_eq!(inventory.remaining(E492_LEADER, trade.token), U256::ZERO);
        let mut open = OpenBook::default();
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x74)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "WouldFire");
        let inv = inventory.get(E492_LEADER, trade.token).unwrap();
        assert_eq!(inv.received, trade.amount_out_min);
        assert_eq!(inv.sold, U256::ZERO);
        assert_eq!(
            inventory.remaining(E492_LEADER, trade.token),
            trade.amount_out_min
        );
    }

    #[test]
    fn held_add_does_not_reset_inventory() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let our_size = U256::from(500_000u64);
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorProportion;
        cfg.reentries = true;
        cfg.size_by_asset.insert(USDG, our_size);
        roster.upsert(E492_LEADER, cfg);
        let decoded = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::repeat_byte(0x75),
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(trade) = decoded else {
            panic!("exact");
        };
        let mut pos = mirror_sell_position();
        pos.token = trade.token;
        pos.leader = E492_LEADER;
        pos.exit_mode = ExitMode::MirrorProportion;
        pos.amount = U256::from(10).pow(U256::from(20));
        pos.fill_known = true;
        pos.funding_asset = USDG;
        pos.route = trade.route.clone();
        let mut open = OpenBook {
            positions: vec![pos],
        };
        let mut inventory = InventoryBook::default();
        inventory.correct_received(E492_LEADER, trade.token, U256::from(100));
        inventory.observe_exact(&{
            let mut s = trade.clone();
            s.is_sell = true;
            s.amount_in = U256::from(40);
            s
        });
        let sold_before = inventory.get(E492_LEADER, trade.token).unwrap().sold;
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x75)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].exit.as_deref(), Some("Add"));
        let inv = inventory.get(E492_LEADER, trade.token).unwrap();
        assert_eq!(inv.sold, sold_before);
        assert_eq!(inv.received, U256::from(100));
        assert!(inv.needs_raise);
        assert!(inv.receipt_resolved);
        pool.unreserve(0);
    }

    /// Run one e492 leader buy through detect with a contested set; return rows,
    /// whether the pool was left untouched, and how many positions opened.
    fn measured_buy(
        hash_byte: u8,
        contested: Option<&HashSet<Address>>,
    ) -> (Vec<TapeRow>, bool, usize) {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = roster_sized(E492_LEADER, USDG, U256::from(100_000_000u64));
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested,
            packed_out: None,
        };
        let rows = detect_txs(
            &[e492_elon_buy(hash_byte)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            Some(500),
        );
        let untouched = pool.nonce(0) == 7 && !pool.reserved(0);
        if pool.reserved(0) {
            pool.rollback(0);
        }
        (rows, untouched, open.positions.len())
    }

    fn elon_token() -> Address {
        let decoded = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::ZERO,
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        );
        match decoded {
            Decoded::Exact(t) => t.token,
            _ => panic!("exact"),
        }
    }

    #[test]
    fn a_contested_buy_fires_and_is_marked_on_the_row() {
        // Someone traded the same token in a later frame of the batch. Pure execution:
        // the buy fires exactly as before; the tape records that it was contested.
        let later = HashSet::from([elon_token()]);
        let (rows, untouched, opened) = measured_buy(0x78, Some(&later));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].min_out_bps, Some(500));
        assert!(rows[0].contested);
        assert!(rows[0].signed.is_some());
        assert_eq!(rows[0].claim_index, Some(0));
        assert_eq!(rows[0].leader_seq, Some(500));
        assert!(!untouched, "the claim was taken");
        assert_eq!(opened, 1);
    }

    #[test]
    fn an_uncontested_buy_in_a_burst_is_not_marked() {
        let later = HashSet::from([Address::repeat_byte(0xee), Address::repeat_byte(0xef)]);
        let (rows, _, opened) = measured_buy(0x79, Some(&later));
        assert_eq!(rows[0].decision, "WouldFire");
        assert!(!rows[0].contested);
        assert_eq!(opened, 1);
        let (rows, _, _) = measured_buy(0x7c, None);
        assert!(!rows[0].contested, "no batch context: not contested");
    }

    #[test]
    fn detect_min_out_uses_slippage_for() {
        let src = include_str!("detect.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        assert!(src.contains("slippage_for(trade)") || src.contains("slippage_for(t)"));
        assert_eq!(src.matches("slippage_for").count(), 4);
    }

    #[test]
    fn detect_has_no_lateness_skip() {
        let src = include_str!("detect.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        for word in ["FeedBehind", "Contested)", "feed_off", "feed_behind"] {
            assert!(
                !body.contains(word),
                "{word}: a late or contested buy is measured, never skipped"
            );
        }
    }

    #[test]
    fn tokens_traded_sees_the_leader_buy_token_and_ignores_noise() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let idx = WarmIndex::default();
        let mut noise = e492_elon_buy(0x7a);
        noise.to = Some(Address::repeat_byte(0x99));
        let got = tokens_traded(&[e492_elon_buy(0x7b), noise], &idx, &venues);
        assert_eq!(got, HashSet::from([elon_token()]));
        assert!(tokens_traded(&[], &idx, &venues).is_empty());
    }

    #[test]
    fn a_contested_leader_sell_still_fires() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let decoded = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::repeat_byte(0x62),
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(trade) = decoded else {
            panic!("exact");
        };
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorSell;
        roster.upsert(E492_LEADER, cfg);
        let mut pos = mirror_sell_position();
        pos.token = trade.token;
        pos.route = trade.route.clone();
        pos.amount = U256::from(10).pow(U256::from(20));
        let mut open = OpenBook {
            positions: vec![pos],
        };
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let _guard = crate::fire::lock_approvals();
        crate::fire::note_approved(trade.token);
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let txs = vec![e492_sell_tx(E492_LEADER, trade.token, 0x62)];
        let later = HashSet::from([trade.token]);
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: Some(&later),
            packed_out: None,
        };
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].exit.as_deref(), Some("Dump"));
        assert!(
            rows[0].signed.as_ref().is_some_and(|s| !s.is_empty()),
            "nothing about lateness may hold our exit: {}",
            rows[0].decision
        );
        assert_eq!(rows[0].claim_index, Some(0));
        pool.unreserve(0);
    }

    /// 2026-09-04 17:44: a proportional exit landed N+2 and reverted `Slippage()`
    /// because its floor was the leader's pre-impact quote. Slice exits go at the
    /// position floor like `Dump`; the implied figure is taped, not enforced.
    #[test]
    fn proportional_exit_sells_at_position_floor_and_tapes_implied() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let decoded = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::repeat_byte(0x63),
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(trade) = decoded else {
            panic!("exact");
        };
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorProportion;
        roster.upsert(E492_LEADER, cfg);
        let mut pos = mirror_sell_position();
        pos.exit_mode = ExitMode::MirrorProportion;
        pos.token = trade.token;
        pos.route = trade.route.clone();
        pos.amount = U256::from(10).pow(U256::from(20));
        pos.exit_min_out = U256::from(7);
        let mut open = OpenBook {
            positions: vec![pos],
        };
        let mut inventory = InventoryBook::default();
        // Leader holds 100 units and sells 1 (e492_sell_tx amountIn = 1): a slice.
        inventory.correct_received(E492_LEADER, trade.token, U256::from(100));
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let _guard = crate::fire::lock_approvals();
        crate::fire::note_approved(trade.token);
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let txs = vec![e492_sell_tx(E492_LEADER, trade.token, 0x63)];
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &txs,
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0].exit.as_deref().is_some_and(|e| e.contains("Slice")),
            "a partial leader sell is a slice: {:?}",
            rows[0].exit
        );
        let raw = rows[0].signed.as_deref().expect("signed exit");
        let tx = crate::recover::recover_one(raw).expect("decode our sell");
        // execute(...) word 1 = amount, word 2 = minOut (see 0x5e9b82… on chain).
        let min_out_word = U256::from_be_slice(&tx.input[4 + 64..4 + 96]);
        assert_eq!(
            min_out_word,
            U256::from(7),
            "slice exit sells at pos.exit_min_out, not the leader's pre-impact ratio"
        );
        let implied = rows[0].min_out_implied.expect("implied floor taped");
        assert!(
            implied > U256::from(7),
            "the implied figure is still measured: {implied}"
        );
        pool.unreserve(0);
    }

    #[test]
    fn non_roster_exact_does_not_seed_inventory() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(E492_LEADER, LeaderCfg::default());
        let stranger = Address::repeat_byte(0x99);
        let mut tx = e492_elon_buy(0x76);
        tx.from = stranger;
        let decoded = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: tx.tx_hash,
                from: stranger,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: tx.input.clone(),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(trade) = decoded else {
            panic!("exact");
        };
        let mut open = OpenBook::default();
        let mut inventory = InventoryBook::default();
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let _ = detect_txs(
            &[tx],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert!(inventory.get(stranger, trade.token).is_none());
        assert!(inventory.get(E492_LEADER, trade.token).is_none());
    }

    #[test]
    fn ur_tx_with_three_trades_yields_three_rows_with_trade_index() {
        use crate::ur::{UrVenue, UR_ROUTER};
        let leader = address!("e90c0a6c84125e82b1f8f5f3167953e73338f964");
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x81),
            from: leader,
            to: Some(UR_ROUTER),
            value: U256::from(4_000_000_000_000_000_000u128),
            input: Bytes::copy_from_slice(include_bytes!("../testdata/ur_v3_v4_chain_buy.bin")),
        }];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::with_min_leader_wei(U256::ZERO);
        cfg.first_buy_wins = false;
        roster.upsert(leader, cfg);
        let mut state = DeskState::default();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (gmgn, e492, pons) = (GmgnVenue, crate::e492::E492Venue, PonsVenue);
        let ur = UrVenue;
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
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
        assert_eq!(rows.len(), 3);
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row.tx_hash, B256::repeat_byte(0x81));
            assert_eq!(row.venue, Some(VenueId::Ur));
            assert_eq!(row.tier, "exact");
            assert_eq!(row.trade_index, Some(i as u8));
            assert_eq!(row.decision, "WouldFire", "row {i}: {}", row.decision);
        }
        assert_eq!(rows[2].command_types, vec![1, 2]);
        assert!(!rows[2].hooked);
    }

    #[test]
    fn non_ur_tx_still_yields_exactly_one_row() {
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x82),
            from: Address::repeat_byte(0x11),
            to: Some(Address::repeat_byte(0x22)),
            value: U256::ZERO,
            input: Bytes::new(),
        }];
        let mut roster = Roster::default();
        let mut state = DeskState::default();
        let mut idx = WarmIndex::default();
        let (gmgn, e492, pons) = (GmgnVenue, crate::e492::E492Venue, PonsVenue);
        let ur = crate::ur::UrVenue;
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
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
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].trade_index, None);
    }

    fn packed_917f(flag: u8, token_a: Address, token_b: Address, hi: U256, lo: U256) -> Bytes {
        let mut v = Vec::with_capacity(73);
        v.push(flag);
        v.extend_from_slice(token_a.as_slice());
        v.extend_from_slice(token_b.as_slice());
        let hi_b = hi.to_be_bytes::<32>();
        let lo_b = lo.to_be_bytes::<32>();
        v.extend_from_slice(&hi_b[16..]);
        v.extend_from_slice(&lo_b[16..]);
        Bytes::from(v)
    }

    fn vault_tx(to: Address, hash_byte: u8, input: Bytes) -> RecoveredTx {
        RecoveredTx {
            tx_hash: B256::repeat_byte(hash_byte),
            from: Address::repeat_byte(0x11),
            to: Some(to),
            value: U256::ZERO,
            input,
        }
    }

    fn cfg_917f() -> LeaderCfg {
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorOrTimer;
        cfg.hold_secs = 900;
        cfg.reentries = true;
        cfg.first_buy_wins = false;
        cfg.after_leader_sell = true;
        cfg.size_by_asset.insert(USDG, U256::from(1_000_000u64));
        cfg
    }

    fn vault_fold() -> (
        crate::vault::VaultVenue,
        GmgnVenue,
        crate::e492::E492Venue,
        PonsVenue,
        crate::ur::UrVenue,
    ) {
        (
            crate::vault::VaultVenue,
            GmgnVenue,
            crate::e492::E492Venue,
            PonsVenue,
            crate::ur::UrVenue,
        )
    }

    #[test]
    fn first_buy_is_awaiting_leader_sell() {
        let (vault, gmgn, e492, pons, ur) = vault_fold();
        let venues: [&dyn Venue; 5] = [&vault, &gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(crate::types::VAULT_917F, cfg_917f());
        let mut inventory = InventoryBook::default();
        let mut open = OpenBook::default();
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &[vault_tx(
                crate::types::VAULT_917F,
                0xa1,
                packed_917f(1, TOKEN, Address::ZERO, U256::ZERO, U256::from(1000)),
            )],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(AwaitingLeaderSell)");
        let inv = inventory.get(crate::types::VAULT_917F, TOKEN).unwrap();
        assert!(inv.received > U256::ZERO);
        assert!(inv.sold.is_zero());
    }

    #[test]
    fn sell_without_our_bag_stamps_sold() {
        let (vault, gmgn, e492, pons, ur) = vault_fold();
        let venues: [&dyn Venue; 5] = [&vault, &gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(crate::types::VAULT_917F, cfg_917f());
        let mut inventory = InventoryBook::default();
        let mut open = OpenBook::default();
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let _ = detect_txs(
            &[vault_tx(
                crate::types::VAULT_917F,
                0xa1,
                packed_917f(1, TOKEN, Address::ZERO, U256::ZERO, U256::from(1000)),
            )],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        let rows = detect_txs(
            &[vault_tx(
                crate::types::VAULT_917F,
                0xa2,
                packed_917f(2, TOKEN, Address::ZERO, U256::from(400), U256::ZERO),
            )],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(LeaderSell)");
        let inv = inventory.get(crate::types::VAULT_917F, TOKEN).unwrap();
        assert!(inv.sold > U256::ZERO);
        assert!(inventory.remaining(crate::types::VAULT_917F, TOKEN) > U256::ZERO);
        assert!(open.matching(crate::types::VAULT_917F, TOKEN).is_none());
    }

    #[test]
    fn leftover_buy_would_fire() {
        let (vault, gmgn, e492, pons, ur) = vault_fold();
        let venues: [&dyn Venue; 5] = [&vault, &gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(crate::types::VAULT_917F, cfg_917f());
        let mut inventory = InventoryBook::default();
        let mut open = OpenBook::default();
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let _ = detect_txs(
            &[
                vault_tx(
                    crate::types::VAULT_917F,
                    0xa1,
                    packed_917f(1, TOKEN, Address::ZERO, U256::ZERO, U256::from(1000)),
                ),
                vault_tx(
                    crate::types::VAULT_917F,
                    0xa2,
                    packed_917f(2, TOKEN, Address::ZERO, U256::from(400), U256::ZERO),
                ),
            ],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        let rows = detect_txs(
            &[vault_tx(
                crate::types::VAULT_917F,
                0xa3,
                packed_917f(1, TOKEN, Address::ZERO, U256::ZERO, U256::from(200)),
            )],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "WouldFire");
        assert_eq!(rows[0].venue, Some(VenueId::Vault));
    }

    #[test]
    fn leftover_does_not_reset_sold() {
        let (vault, gmgn, e492, pons, ur) = vault_fold();
        let venues: [&dyn Venue; 5] = [&vault, &gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(crate::types::VAULT_917F, cfg_917f());
        let mut inventory = InventoryBook::default();
        let mut open = OpenBook::default();
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let _ = detect_txs(
            &[
                vault_tx(
                    crate::types::VAULT_917F,
                    0xa1,
                    packed_917f(1, TOKEN, Address::ZERO, U256::ZERO, U256::from(1000)),
                ),
                vault_tx(
                    crate::types::VAULT_917F,
                    0xa2,
                    packed_917f(2, TOKEN, Address::ZERO, U256::from(400), U256::ZERO),
                ),
                vault_tx(
                    crate::types::VAULT_917F,
                    0xa3,
                    packed_917f(1, TOKEN, Address::ZERO, U256::ZERO, U256::from(200)),
                ),
            ],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        let inv = inventory.get(crate::types::VAULT_917F, TOKEN).unwrap();
        assert!(inv.sold > U256::ZERO, "leftover WouldFire must keep sold");
    }

    #[test]
    fn flatten_then_buy_is_awaiting() {
        let (vault, gmgn, e492, pons, ur) = vault_fold();
        let venues: [&dyn Venue; 5] = [&vault, &gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(crate::types::VAULT_917F, cfg_917f());
        let mut inventory = InventoryBook::default();
        let mut open = OpenBook::default();
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        {
            let mut exit = ExitCtx {
                open: &mut open,
                inventory: &mut inventory,
                queued: &mut queued,
            };
            let _ = detect_txs(
                &[
                    vault_tx(
                        crate::types::VAULT_917F,
                        0xa1,
                        packed_917f(1, TOKEN, Address::ZERO, U256::ZERO, U256::from(1000)),
                    ),
                    vault_tx(
                        crate::types::VAULT_917F,
                        0xa2,
                        packed_917f(2, TOKEN, Address::ZERO, U256::from(1000), U256::ZERO),
                    ),
                ],
                false,
                &mut roster,
                &mut state,
                &mut idx,
                &venues,
                None,
                Some(&mut exit),
                None,
            );
        }
        assert_eq!(
            inventory.remaining(crate::types::VAULT_917F, TOKEN),
            U256::ZERO
        );
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &[vault_tx(
                crate::types::VAULT_917F,
                0xa3,
                packed_917f(1, TOKEN, Address::ZERO, U256::ZERO, U256::from(500)),
            )],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(AwaitingLeaderSell)");
    }

    #[test]
    fn two_cb2_second_buy_already_held() {
        let (vault, gmgn, e492, pons, ur) = vault_fold();
        let venues: [&dyn Venue; 5] = [&vault, &gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorOrTimer;
        cfg.hold_secs = 60;
        cfg.reentries = false;
        cfg.first_buy_wins = true;
        cfg.after_leader_sell = false;
        cfg.size_by_asset.insert(USDG, U256::from(1_000_000u64));
        roster.upsert(crate::types::VAULT_2CB2, cfg);
        let mut inventory = InventoryBook::default();
        let mut open = OpenBook::default();
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let input = Bytes::copy_from_slice(include_bytes!("../testdata/vault/2cb2_buy_1.bin"));
        let first = detect_txs(
            &[vault_tx(crate::types::VAULT_2CB2, 0xb1, input.clone())],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(first[0].decision, "WouldFire");
        let token = first[0].token.unwrap();
        roster.note_token(crate::types::VAULT_2CB2, token);
        let second = detect_txs(
            &[vault_tx(crate::types::VAULT_2CB2, 0xb2, input)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(second[0].decision, "Skip(AlreadyHeld)");
    }

    #[test]
    fn vault_classified_does_not_patched_copy() {
        let (vault, gmgn, e492, pons, ur) = vault_fold();
        let venues: [&dyn Venue; 5] = [&vault, &gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.size_by_asset
            .insert(WETH, U256::from(2_200_000_000_000_000u128));
        roster.upsert(LEADER, cfg);
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0xc1),
            from: LEADER,
            to: Some(crate::types::VAULT_917F),
            value: U256::from(250_000_000_000_000_000u64),
            input: packed_917f(1, TOKEN, Address::ZERO, U256::ZERO, U256::from(1)),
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
        assert_eq!(rows[0].venue, Some(VenueId::Vault));
        assert_ne!(rows[0].venue, Some(VenueId::Patched));
        assert_ne!(rows[0].decision, "WouldFire");
    }

    #[test]
    fn leftover_sell_dumps_when_we_hold() {
        let (vault, gmgn, e492, pons, ur) = vault_fold();
        let venues: [&dyn Venue; 5] = [&vault, &gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(crate::types::VAULT_917F, cfg_917f());
        let mut pos = mirror_sell_position();
        pos.leader = crate::types::VAULT_917F;
        pos.token = TOKEN;
        pos.exit_mode = ExitMode::MirrorOrTimer;
        pos.venue = VenueId::Vault;
        pos.amount = U256::from(100);
        pos.fill_known = true;
        pos.route = Route::Uniswap(crate::vault::resolve_route(TOKEN, Address::ZERO));
        let mut open = OpenBook {
            positions: vec![pos],
        };
        let mut inventory = InventoryBook::default();
        inventory.correct_received(crate::types::VAULT_917F, TOKEN, U256::from(1000));
        inventory.observe_exact(&crate::types::LeaderTrade {
            tx_hash: B256::repeat_byte(0xa2),
            leader: crate::types::VAULT_917F,
            venue: VenueId::Vault,
            token: TOKEN,
            amount_in: U256::from(400),
            amount_out_min: U256::ZERO,
            route: Route::Uniswap(vec![]),
            min_out_basis: crate::types::MinOutBasis::AbsoluteFloor,
            is_sell: true,
            unknown_cmd: 0,
        });
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &[vault_tx(
                crate::types::VAULT_917F,
                0xa8,
                packed_917f(2, TOKEN, Address::ZERO, U256::from(400), U256::ZERO),
            )],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "Skip(LeaderSell)");
        assert_eq!(rows[0].exit.as_deref(), Some("Dump"));
    }

    #[test]
    fn leftover_second_buy_while_held_is_add() {
        let (vault, gmgn, e492, pons, ur) = vault_fold();
        let venues: [&dyn Venue; 5] = [&vault, &gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        roster.upsert(crate::types::VAULT_917F, cfg_917f());
        let hops = crate::vault::resolve_route(TOKEN, Address::ZERO);
        let mut pos = mirror_sell_position();
        pos.leader = crate::types::VAULT_917F;
        pos.token = TOKEN;
        pos.exit_mode = ExitMode::MirrorOrTimer;
        pos.venue = VenueId::Vault;
        pos.amount = U256::from(10).pow(U256::from(20));
        pos.fill_known = true;
        pos.funding_asset = USDG;
        pos.route = Route::Uniswap(hops);
        let mut open = OpenBook {
            positions: vec![pos],
        };
        let mut inventory = InventoryBook::default();
        inventory.correct_received(crate::types::VAULT_917F, TOKEN, U256::from(1000));
        {
            let sell = crate::types::LeaderTrade {
                tx_hash: B256::repeat_byte(0xa2),
                leader: crate::types::VAULT_917F,
                venue: VenueId::Vault,
                token: TOKEN,
                amount_in: U256::from(400),
                amount_out_min: U256::ZERO,
                route: Route::Uniswap(vec![]),
                min_out_basis: crate::types::MinOutBasis::AbsoluteFloor,
                is_sell: true,
                unknown_cmd: 0,
            };
            inventory.observe_exact(&sell);
            let _ = sell;
        }
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let (mut pool, _, signers) = pool_for(USDG, U256::from(1_000_000_000u64));
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let fire = FireHook {
            pool: &mut pool,
            signers: &signers,
            arm: true,
            contested: None,
            packed_out: None,
        };
        let rows = detect_txs(
            &[vault_tx(
                crate::types::VAULT_917F,
                0xa9,
                packed_917f(1, TOKEN, Address::ZERO, U256::ZERO, U256::from(200)),
            )],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            Some(fire),
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].exit.as_deref(), Some("Add"));
    }

    #[test]
    fn reset_on_new_bag_still_runs_without_after_leader_sell() {
        let (gmgn, e492, pons, ur) = venues();
        let venues: [&dyn Venue; 4] = [&gmgn, &e492, &pons, &ur];
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorProportion;
        cfg.reentries = true;
        assert!(!cfg.after_leader_sell);
        roster.upsert(E492_LEADER, cfg);
        let decoded = crate::e492::E492Venue.decode(
            &crate::types::FeedTx {
                tx_hash: B256::repeat_byte(0x74),
                from: E492_LEADER,
                to: E492_ROUTER,
                value: U256::ZERO,
                input: Bytes::copy_from_slice(include_bytes!("../testdata/e492_elon.bin")),
            },
            &WarmIndex::default(),
        );
        let Decoded::Exact(trade) = decoded else {
            panic!("exact");
        };
        let mut inventory = InventoryBook::default();
        inventory.correct_received(E492_LEADER, trade.token, U256::from(50));
        inventory.observe_exact(&{
            let mut s = trade.clone();
            s.is_sell = true;
            s.amount_in = U256::from(80);
            s
        });
        let mut open = OpenBook::default();
        let mut queued = Vec::new();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let mut exit = ExitCtx {
            open: &mut open,
            inventory: &mut inventory,
            queued: &mut queued,
        };
        let rows = detect_txs(
            &[e492_elon_buy(0x74)],
            false,
            &mut roster,
            &mut state,
            &mut idx,
            &venues,
            None,
            Some(&mut exit),
            None,
        );
        assert_eq!(rows[0].decision, "WouldFire");
        let inv = inventory.get(E492_LEADER, trade.token).unwrap();
        assert_eq!(inv.sold, U256::ZERO);
        assert_eq!(inv.received, trade.amount_out_min);
    }

    #[test]
    fn detect_notes_ff49_side_after_decode() {
        let src = include_str!("detect.rs");
        let decode = src.find("decode_all").expect("decode_all");
        let needle = format!("{}{}", "ff49::note_side", "(idx, trade.is_sell)");
        let note = src.find(&needle).expect("note_side");
        assert!(decode < note);
    }
}
