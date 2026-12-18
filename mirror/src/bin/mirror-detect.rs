use alloy::primitives::{Address, B256};
use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use mirror::bench::{gate_ok, percentile_ns};
use mirror::blocks::FrameSource;
use mirror::book::{
    balances_path_beside_state, book_path_beside_state, burns_path_beside_state, BookState,
    BOOK_FULL_LOAD_MAX,
};
use mirror::br_send::SendPath;
use mirror::burns::Burns;
use mirror::classify::classify;
use mirror::cmd::{apply_cmd, EngineCmd};
use mirror::curve::{
    delayed_packed_reason, lane_a_reason, lane_a_should_dump, lane_a_tp_min_out,
    proportion_tp_gate, proportion_tp_hit, proportion_tp_sell, refresh_unfired_tps, CurveBook,
};
use mirror::detect::{detect_txs, tokens_traded, warmup, ExitCtx, FireHook, OpenBook};
use mirror::e492::E492Venue;
use mirror::feed::{parse_feed_frame, FeedFrame};
use mirror::feed_reader;
use mirror::fire::{prepare_sell, sign_packed_sell};
use mirror::gmgn::GmgnVenue;
use mirror::hot_path::{chain_lag, keep_newest, unseen_blocks};
use mirror::inbox::{contested_after, drain, split_newest};
use mirror::index::WarmIndex;
use mirror::instant::InstantVenue;
use mirror::inventory::{raise_received, InventoryBook};
use mirror::live::{
    apply_exit_result, apply_owner_follow, apply_packed_buy_hold, apply_packed_results,
    apply_sell_dualpath_undo, apply_send_result, classify_send, dualpath_undo_bag, hand_off_add,
    hand_off_arm, hand_off_exit, hand_off_kind, hand_off_packed, hand_off_send, heal_nonce,
    keep_buy_position, sell_quote_clears_reject, should_arm, spin_deadline, spin_window, warm_wait,
    NonceAction, SendKind, SendMsg,
};
use mirror::mark::{
    eth_call_rpc_body, parse_eth_call_bytes, proceeds_from_return, quote_calls, quote_gate,
    quote_key, QuoteCall, QuoteClock, QuotePath, QUOTE_GAP,
};
use mirror::patched::PatchedVenue;
use mirror::pons::PonsVenue;
use mirror::reconcile::{
    apply_add_outcome, apply_outcome, apply_pending_exit_outcome, catch_down_delta, catch_up_delta,
    compact_outstanding, confirm_ghost, confirm_never, discovered_fill, exit_of,
    fast_inventory_open, fast_window_since, is_ghost_row, nonce_read_needed, parse_inclusion,
    parse_receipt, pending_exit_after_fill, receipt_block, refire_exit, resolve_pending, sweep_pin,
    try_balance_of, unfilled_is_never, FillApply, FillOutcome, PendingExit,
};
use mirror::recover::{
    recover_claimed, recover_one, recover_parallel, recover_router_bound, signed_hash,
    split_claimed,
};
use mirror::replay::{
    detect_once, format_census, load_replay, load_roster, summarize, write_tape_jsonl,
};
use mirror::roster::{Roster, SkipReason};
use mirror::send::{write_funding_snapshot, DualPath, HeadCache};
use mirror::sign::signed_nonce;
use mirror::sink::{spawn_io, IoSink};
use mirror::state::{
    read_control_patched, read_control_paused, state_to_persist, ControlFlag, DeskState,
};
use mirror::tape::{tape_hot_path, TapeRow};
use mirror::timer::{deadline_of, TimerHeap, TimerJob};
use mirror::types::{is_funding_asset, ExitMode, FeedTx, Fraction, OutKind, Position, VenueId};
use mirror::ur::UrVenue;
use mirror::url::{feed_tier_from_env, feed_token_from_env, feed_url, require_local_feed_url};
use mirror::v2_router::V2RouterVenue;
use mirror::vault::VaultVenue;
use mirror::venue::Venue;
use mirror::wallets::load_pool_from_env;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::File;
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_tungstenite::{connect_async, tungstenite::Message};

const DEFAULT_FEED: &str = "ws://127.0.0.1:9642/feed";
/// How many blocks behind the exec head the race will fetch. Deeper than this
/// the feed's own backlog replay is the cheaper path.
const RACE_DEPTH: u64 = 4;
/// Block numbers remembered for cross-source dedupe.
const DEDUPE_WINDOW: u64 = 4096;

/// Sidecar sell: sign `pending` for `p`, book it (`sold`, `pending`, `claimed`),
/// hand it to the send thread. Rewinds the book if the hand-off fails. Used for
/// the post-fill mirror sell and for re-firing an exit that failed on chain.
fn venue_of<'a>(id: VenueId, venues: &'a [&dyn Venue]) -> Option<&'a dyn Venue> {
    venues.iter().copied().find(|v| v.id() == id)
}

fn note_ff49_arm_frame(
    idx: &mut mirror::index::WarmIndex,
    dual: &Option<DualPath>,
    block: u64,
    txs: &[mirror::recover::RecoveredTx],
) {
    let Some(dual) = dual.as_ref() else {
        return;
    };
    let Some(tx) = txs.iter().find(|tx| {
        tx.to == Some(mirror::ff49::EXEC) && mirror::ff49::arm_token(&tx.input).is_some()
    }) else {
        return;
    };
    let Some(token) = mirror::ff49::arm_token(&tx.input) else {
        return;
    };
    let Some(words) = dual.ff49_words(Some(block)) else {
        return;
    };
    if token == words.slot2 {
        mirror::ff49::note_arm(idx, token, words.slot2, words.slot7, words.slot15);
    }
}

fn sidecar_fire_exit(
    wallet: &mirror::live::SharedWallet,
    open: &Mutex<OpenBook>,
    tx: &std::sync::mpsc::SyncSender<SendMsg>,
    io: &IoSink,
    venues: &[&dyn Venue],
    p: &Position,
    pending: &PendingExit,
    mark_tp: bool,
) {
    let Some(venue) = venue_of(p.venue, venues) else {
        return;
    };
    let signed = {
        let mut w = wallet.lock().unwrap();
        w.as_mut().map(|(pool, signers)| {
            prepare_sell(p, pending.amount(), venue, pool, signers, pending.min_out())
        })
    };
    let find = |row: &&mut Position| match p.our_hash {
        Some(h) => row.our_hash == Some(h),
        None => row.leader == p.leader && row.token == p.token,
    };
    match signed {
        Some(Ok((raw, claim))) => {
            {
                let mut open = open.lock().unwrap();
                if let Some(live) = open.positions.iter_mut().find(find) {
                    live.sold = live.sold.saturating_add(pending.amount());
                    live.pending_tp = mark_tp;
                    live.pending = Some(Fraction {
                        num: pending.amount(),
                        den: alloy::primitives::U256::from(1),
                    });
                    if pending.close() {
                        live.claimed = true;
                    }
                }
            }
            let sell_hash = recover_one(&raw).map(|t| t.tx_hash);
            let close = p.should_drop_on_exit(pending.close());
            if !hand_off_exit(
                tx,
                claim.index,
                raw,
                sell_hash,
                Some(p.venue),
                Some(p.token),
                p.leader,
                p.our_hash,
                close,
                pending.amount(),
            ) {
                if let Some((pool, _)) = wallet.lock().unwrap().as_mut() {
                    pool.unreserve(claim.index);
                }
                let mut open = open.lock().unwrap();
                if let Some(live) = open.positions.iter_mut().find(find) {
                    live.sold = live.sold.saturating_sub(pending.amount());
                    live.pending_tp = false;
                    live.pending = p.pending;
                    live.claimed = p.claimed;
                }
            }
        }
        Some(Err(SkipReason::GasBudget)) => {
            tape_gas_budget(io, p);
        }
        _ => {}
    }
}

/// One `Skip(GasBudget)` row per bag per `GAS_BUDGET_TAPE_GAP`, not one per
/// pass. The fee quote outage is one fact; callers retry every pass regardless.
const GAS_BUDGET_TAPE_GAP: Duration = Duration::from_secs(5);

fn tape_gas_budget(io: &IoSink, p: &Position) {
    static LAST: std::sync::OnceLock<Mutex<HashMap<B256, Instant>>> = std::sync::OnceLock::new();
    let key = quote_key(p);
    let now = Instant::now();
    {
        let mut last = LAST.get_or_init(Default::default).lock().unwrap();
        if last
            .get(&key)
            .is_some_and(|t| now.duration_since(*t) < GAS_BUDGET_TAPE_GAP)
        {
            return;
        }
        last.retain(|_, t| now.duration_since(*t) < GAS_BUDGET_TAPE_GAP * 12);
        last.insert(key, now);
    }
    tape_sidecar_decision(
        io,
        "Skip(GasBudget)",
        p.our_hash.unwrap_or_default(),
        p.our_hash,
        Some(p.venue),
        Some(p.token),
        p.leader,
    );
}

/// Lane A arm hit: tape the arm, then dump the remainder through `sidecar_fire_exit`.
/// TP dumps floor `min_out` at `mark × (1 − exit_floor_bps)`; SL keeps the row's floor.
/// `row` is the row to sell *as*: the caller may have re-routed it (graduated
/// pool) or re-venued it (`Patched` for an `executeResolve` quote); the book
/// row is found by hash, so those overrides only shape the calldata and tape.
#[allow(clippy::too_many_arguments)]
fn fire_lane_a_dump(
    wallet: &mirror::live::SharedWallet,
    open: &Mutex<OpenBook>,
    tx: &std::sync::mpsc::SyncSender<SendMsg>,
    io: &IoSink,
    venues: &[&dyn Venue],
    row: &Position,
    mark: alloy::primitives::U256,
    floor_bps: u32,
) -> bool {
    let rem = row.amount.saturating_sub(row.sold);
    if rem.is_zero() {
        return false;
    }
    let Some(reason) = lane_a_reason(row, mark) else {
        return false;
    };
    tape_sidecar_decision(
        io,
        reason,
        row.our_hash.unwrap_or_default(),
        row.our_hash,
        Some(row.venue),
        Some(row.token),
        row.leader,
    );
    let min_out = if reason == "TakeProfit" {
        lane_a_tp_min_out(mark, floor_bps, row.exit_min_out)
    } else {
        row.exit_min_out
    };
    sidecar_fire_exit(
        wallet,
        open,
        tx,
        io,
        venues,
        row,
        &PendingExit::Dump {
            amount: rem,
            min_out,
        },
        false,
    );
    true
}

/// Proportion rung: sell that share, book it as `pending_tp`, leave the leader notebook alone.
fn fire_proportion_tp(
    wallet: &mirror::live::SharedWallet,
    open: &Mutex<OpenBook>,
    tx: &std::sync::mpsc::SyncSender<SendMsg>,
    io: &IoSink,
    venues: &[&dyn Venue],
    row: &Position,
    mark: alloy::primitives::U256,
    floor_bps: u32,
) -> bool {
    let Some((_, amount)) = proportion_tp_sell(row) else {
        return false;
    };
    if !proportion_tp_hit(row, amount, mark) {
        return false;
    }
    tape_sidecar_decision(
        io,
        "TakeProfit",
        row.our_hash.unwrap_or_default(),
        row.our_hash,
        Some(row.venue),
        Some(row.token),
        row.leader,
    );
    let min_out = lane_a_tp_min_out(mark, floor_bps, row.exit_min_out);
    sidecar_fire_exit(
        wallet,
        open,
        tx,
        io,
        venues,
        row,
        &PendingExit::Slice { amount, min_out },
        true,
    );
    true
}

fn stamp_proportion_tps(open: &Mutex<OpenBook>, roster: &Roster) {
    let mut book = open.lock().unwrap();
    for pos in book.positions.iter_mut() {
        let tps = roster
            .get(pos.leader)
            .map(|c| c.tps.clone())
            .unwrap_or_default();
        refresh_unfired_tps(pos, &tps);
    }
}

enum QueuedInventory {
    Approve {
        index: usize,
        raw: Vec<u8>,
    },
    Sweep {
        index: usize,
        sweep: Vec<u8>,
        approve: Vec<u8>,
    },
}

/// After a patched buy receipt names the meme: sweep a leftover the swapper
/// still holds, then `approve(swapper, MAX)` from the fire EOA. The buy nonce
/// is already spent. This takes the next nonce, or the next pair.
fn queue_eoa_inventory(
    token: Address,
    wallet_index: usize,
    venue: VenueId,
    leader: Address,
    wallet: &mirror::live::SharedWallet,
    tx: &std::sync::mpsc::SyncSender<SendMsg>,
    rpc: &mirror::send::DualPath,
) {
    let as_eoa = wallet
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|(pool, _)| Some(pool.executes_as_eoa(wallet_index)))
        .unwrap_or(false);
    if as_eoa {
        return;
    }
    if token.is_zero() || is_funding_asset(token) || mirror::fire::token_approved(token) {
        return;
    }
    let Some(max_fee) = mirror::sign::cached_max_fee_per_gas() else {
        return;
    };
    let Some((eoa, swapper)) = wallet
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|(pool, _)| pool.pair(wallet_index))
    else {
        return;
    };
    let Some(leftover) = rpc.balance_of(token, swapper) else {
        return;
    };
    let ctx = mirror::types::EncodeCtx {
        swapper,
        recipient: eoa,
    };
    let approve_call = mirror::encode::encode_approve(token, swapper);
    let sweep_call = if leftover.is_zero() {
        None
    } else {
        Some(mirror::encode::encode_sweep(token, leftover, eoa, &ctx))
    };
    let queued = {
        let mut guard = wallet.lock().unwrap();
        let Some((pool, signers)) = guard.as_mut() else {
            return;
        };
        let Some(signer) = signers.get(&eoa) else {
            return;
        };
        if let Some(sweep) = sweep_call.as_ref() {
            let Some(pair) = pool.claim_pair(mirror::types::WETH, alloy::primitives::U256::ZERO)
            else {
                return;
            };
            if pair.index != wallet_index {
                pool.rollback_pair(pair.index);
                return;
            }
            let signed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let sweep_raw = mirror::sign::sign_call(
                    signer,
                    pair.buy_nonce,
                    sweep,
                    mirror::encode::SWEEP_GAS_LIMIT,
                    max_fee,
                );
                let approve_raw = mirror::sign::sign_call(
                    signer,
                    pair.sell_nonce,
                    &approve_call,
                    mirror::encode::APPROVE_GAS_LIMIT,
                    max_fee,
                );
                (sweep_raw, approve_raw)
            }));
            match signed {
                Ok((sweep_raw, approve_raw)) => QueuedInventory::Sweep {
                    index: pair.index,
                    sweep: sweep_raw,
                    approve: approve_raw,
                },
                Err(_) => {
                    pool.rollback_pair(pair.index);
                    return;
                }
            }
        } else {
            let Some(claim) = pool.reserve(wallet_index) else {
                return;
            };
            let signed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                mirror::sign::sign_call(
                    signer,
                    claim.nonce,
                    &approve_call,
                    mirror::encode::APPROVE_GAS_LIMIT,
                    max_fee,
                )
            }));
            match signed {
                Ok(raw) => QueuedInventory::Approve {
                    index: claim.index,
                    raw,
                },
                Err(_) => {
                    pool.rollback(claim.index);
                    return;
                }
            }
        }
    };
    match queued {
        QueuedInventory::Approve { index, raw } => {
            let hash = signed_hash(&raw);
            if !hand_off_kind(
                tx,
                index,
                raw,
                hash,
                Some(venue),
                Some(token),
                leader,
                SendKind::Approve,
                None,
            ) {
                if let Some((pool, _)) = wallet.lock().unwrap().as_mut() {
                    pool.rollback(index);
                }
            }
        }
        QueuedInventory::Sweep {
            index,
            sweep,
            approve,
        } => {
            let hash = signed_hash(&sweep);
            if !hand_off_kind(
                tx,
                index,
                sweep,
                hash,
                Some(venue),
                Some(token),
                leader,
                SendKind::Sweep,
                Some(approve),
            ) {
                if let Some((pool, _)) = wallet.lock().unwrap().as_mut() {
                    pool.rollback_pair(index);
                }
            }
        }
    }
}

fn tape_sidecar_decision(
    io: &IoSink,
    decision: &str,
    hash: B256,
    entry: Option<B256>,
    venue: Option<VenueId>,
    token: Option<Address>,
    leader: Address,
) {
    let mut row = TapeRow::our_exit(hash, entry, venue, token, leader, true);
    row.decision = decision.to_string();
    io.tape(row);
}

fn feed_of(tx: &mirror::recover::RecoveredTx) -> Option<FeedTx> {
    Some(FeedTx {
        tx_hash: tx.tx_hash,
        from: tx.from,
        to: tx.to?,
        value: tx.value,
        input: tx.input.clone(),
    })
}

fn observe_frame_curves(
    recovered: &[mirror::recover::RecoveredTx],
    idx: &mirror::index::WarmIndex,
    curves: &mut CurveBook,
) {
    let pons = PonsVenue;
    for tx in recovered {
        let Some(feed) = feed_of(tx) else {
            continue;
        };
        curves.observe_tx(&feed, idx, &pons);
    }
}

fn find_row<'a>(open: &'a mut OpenBook, p: &Position) -> Option<&'a mut Position> {
    match p.our_hash {
        Some(h) => open
            .positions
            .iter_mut()
            .find(|row| row.our_hash == Some(h)),
        None => open
            .positions
            .iter_mut()
            .find(|row| row.leader == p.leader && row.token == p.token),
    }
}

fn post_delayed_packed_sell(
    p: &Position,
    reason: &str,
    open: &Mutex<OpenBook>,
    tx: &std::sync::mpsc::SyncSender<SendMsg>,
    io: &IoSink,
) {
    let Some(raw) = p.delayed_sell.clone().filter(|s| !s.is_empty()) else {
        return;
    };
    let remaining = {
        let mut g = open.lock().unwrap();
        let Some(live) = find_row(&mut g, p) else {
            return;
        };
        if live.claimed {
            return;
        }
        let rem = live.amount.saturating_sub(live.sold);
        if rem.is_zero() {
            return;
        }
        live.sold = live.sold.saturating_add(rem);
        live.pending = Some(Fraction {
            num: rem,
            den: alloy::primitives::U256::from(1),
        });
        live.claimed = true;
        rem
    };
    let sell_hash = signed_hash(&raw);
    if !hand_off_exit(
        tx,
        p.wallet_index,
        raw,
        sell_hash,
        Some(p.venue),
        Some(p.token),
        p.leader,
        p.our_hash,
        true,
        remaining,
    ) {
        let mut g = open.lock().unwrap();
        if let Some(live) = find_row(&mut g, p) {
            live.sold = live.sold.saturating_sub(remaining);
            live.pending = None;
            live.claimed = false;
        }
        return;
    }
    tape_sidecar_decision(
        io,
        reason,
        sell_hash.unwrap_or_default(),
        p.our_hash,
        Some(p.venue),
        Some(p.token),
        p.leader,
    );
}

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn unix_now_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// Polls `control.json` and the roster file so the recv loop never stats or
/// reads anything. `paused` and `patched_copy` land in the flag; a changed
/// roster is sent whole.
fn spawn_control_watcher(
    persist: Option<PathBuf>,
    roster_path: Option<PathBuf>,
    control: Arc<ControlFlag>,
    roster_tx: std::sync::mpsc::Sender<Roster>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut roster_mtime: Option<std::time::SystemTime> = roster_path
            .as_deref()
            .and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
        while !stop.load(Ordering::Relaxed) {
            control.publish(read_control_paused(persist.as_deref()));
            control.publish_patched(read_control_patched(persist.as_deref()));
            if let Some(path) = roster_path.as_deref() {
                if let Ok(mtime) = std::fs::metadata(path).and_then(|m| m.modified()) {
                    if roster_mtime.map(|prev| mtime > prev).unwrap_or(true) {
                        if let Ok(fresh) = load_roster(Some(path)) {
                            if roster_tx.send(fresh).is_err() {
                                return;
                            }
                            roster_mtime = Some(mtime);
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    })
}

fn persist_book(path: &Path, nonce: u64, open: &Mutex<OpenBook>, inv: &Mutex<InventoryBook>) {
    let snap = {
        let open = open.lock().unwrap();
        let mut inv = inv.lock().unwrap();
        BookState::capture(nonce, &open, &mut inv)
    };
    let _ = snap.save(path);
}

fn main() {
    if let Err(err) = run() {
        eprintln!("mirror-detect: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // Boot line: which swapper hop kinds the decoders may emit on this box
    // (`MIRROR_SWAPPER_PONS_CURVE`). Read once; no secrets.
    eprintln!(
        "swapper_caps pons_curve={}",
        mirror::encode::swapper_caps().pons_curve
    );
    let mut args = env::args().skip(1);
    let cmd = args.next().unwrap_or_else(|| "replay".to_string());
    match cmd.as_str() {
        "replay" => cmd_replay(&args.collect::<Vec<_>>()),
        "live" => {
            let n = mirror::affinity::cpu_count();
            let mut b = tokio::runtime::Builder::new_multi_thread();
            b.enable_all();
            if n >= 4 {
                b.worker_threads(2).on_thread_start(|| {
                    mirror::affinity::pin_helpers();
                });
            }
            let rt = b.build()?;
            rt.block_on(cmd_live(&args.collect::<Vec<_>>()))
        }
        other => Err(anyhow!("unknown command {other}; want replay|live")),
    }
}

fn cmd_replay(args: &[String]) -> Result<()> {
    let mut path: Option<PathBuf> = None;
    let mut roster_path: Option<PathBuf> = None;
    let mut tape_path: Option<PathBuf> = None;
    let mut state_path: Option<PathBuf> = None;
    let mut unpause = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--roster" => {
                i += 1;
                roster_path = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| anyhow!("--roster needs a value"))?,
                ));
            }
            "--tape" => {
                i += 1;
                tape_path = Some(PathBuf::from(
                    args.get(i).ok_or_else(|| anyhow!("--tape needs a value"))?,
                ));
            }
            "--state" => {
                i += 1;
                state_path = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| anyhow!("--state needs a value"))?,
                ));
            }
            "--unpause" => unpause = true,
            other if !other.starts_with('-') => path = Some(PathBuf::from(other)),
            other => return Err(anyhow!("unknown replay flag {other}")),
        }
        i += 1;
    }
    let path = path.ok_or_else(|| anyhow!("replay needs a jsonl path or directory"))?;
    let txs = load_replay(&path)?;
    let mut roster = load_roster(roster_path.as_deref())?;
    let mut state = match &state_path {
        Some(p) => DeskState::load(p)?,
        None => DeskState::new(),
    };
    if unpause {
        state.paused = false;
    }
    let mut idx = WarmIndex::default();
    let rows = detect_once(&txs, false, &mut roster, &mut state, &mut idx);
    if let Some(p) = &state_path {
        state.save(p)?;
    }
    print!("{}", format_census(&summarize(&rows)));
    flush_tape(&rows, tape_path.as_deref())?;
    Ok(())
}

struct LiveMsg {
    arrival: Instant,
    parsed_at: Instant,
    ordinal: usize,
    gap_ns: u64,
    frames: Vec<FeedFrame>,
    #[allow(dead_code)]
    first_byte: Instant,
}

struct WorkerOut {
    recs: Vec<LiveRec>,
    rows: Vec<TapeRow>,
    last_seq: u64,
    skipped_stale: u64,
    coalesced: u64,
    frames_dropped: u64,
    /// Blocks delivered by both sources; the later copy was dropped.
    duplicates: u64,
    msgs: u64,
    state: DeskState,
}

struct LiveRec {
    ordinal: usize,
    seq: u64,
    frames: usize,
    payloads: usize,
    gap_ns: u64,
    parse_ns: u64,
    queue_ns: u64,
    detect_ns: u64,
    total_ns: u64,
}

async fn cmd_live(args: &[String]) -> Result<()> {
    let mut seconds: u64 = 30;
    let mut skip: usize = 20;
    let mut max_frames: usize = 4;
    let mut max_age = Duration::from_millis(100);
    let mut strict = false;
    let mut unpause = false;
    let mut roster_path: Option<PathBuf> = None;
    let mut state_path: Option<PathBuf> = None;
    let mut tape_path: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seconds" => {
                i += 1;
                seconds = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--seconds needs a value"))?
                    .parse()
                    .context("--seconds")?;
            }
            "--skip" => {
                i += 1;
                skip = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--skip needs a value"))?
                    .parse()
                    .context("--skip")?;
            }
            "--max-frames" => {
                i += 1;
                max_frames = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--max-frames needs a value"))?
                    .parse()
                    .context("--max-frames")?;
            }
            "--max-age-ms" => {
                i += 1;
                let ms: u64 = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--max-age-ms needs a value"))?
                    .parse()
                    .context("--max-age-ms")?;
                max_age = Duration::from_millis(ms);
            }
            "--roster" => {
                i += 1;
                roster_path = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| anyhow!("--roster needs a value"))?,
                ));
            }
            "--state" => {
                i += 1;
                state_path = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| anyhow!("--state needs a value"))?,
                ));
            }
            "--tape" => {
                i += 1;
                tape_path = Some(PathBuf::from(
                    args.get(i).ok_or_else(|| anyhow!("--tape needs a value"))?,
                ));
            }
            "--strict" => strict = true,
            "--unpause" => unpause = true,
            other => return Err(anyhow!("unknown live flag {other}")),
        }
        i += 1;
    }
    let feed = env::var("MIRROR_FEED_WS").unwrap_or_else(|_| DEFAULT_FEED.to_string());
    require_local_feed_url(&feed).map_err(|_| anyhow!("refusing non-local mirror feed host"))?;
    let tier = feed_tier_from_env().map_err(|_| anyhow!("invalid MIRROR_FEED_TIER"))?;
    let direct_token = feed_token_from_env();
    let direct_url = match &direct_token {
        Some(tok) => Some(feed_url(tok, tier).map_err(|_| anyhow!("invalid direct feed token"))?),
        None => None,
    };
    eprintln!("feed_tier={}", tier.as_str());
    if direct_token.is_some() {
        eprintln!(
            "feed_reader={}",
            match feed_reader::kind_from_env() {
                feed_reader::FeedReaderKind::Tokio => "tokio",
                feed_reader::FeedReaderKind::Blocking => "blocking",
            }
        );
    }
    let roster = load_roster(roster_path.as_deref())?;
    let mut state = match &state_path {
        Some(p) => DeskState::load(p)?,
        None => DeskState::new(),
    };
    if unpause {
        state.paused = false;
        state.note_dirty();
    }
    if let Some(p) = &state_path {
        if state.take_dirty() {
            state.save(p)?;
        }
    }
    let persist = state_path.clone();
    let roster_watch = roster_path.clone();
    let live_tape = tape_path.clone();
    let keep_census = seconds != 0;
    // Unbounded on purpose: the reader never drops. The worker drains the whole
    // queue per pass and keeps the newest `max_frames` (inbox::split_newest).
    let (tx, rx) = std::sync::mpsc::channel::<LiveMsg>();
    warmup();
    // Second block source: exec RPC blocks the feed has not delivered yet
    // (blocks::run_race). Same mailbox; the worker dedupes by block number.
    let heads = Arc::new(HeadCache::new());
    let feed_hi = Arc::new(AtomicU64::new(0));
    let race_stop = Arc::new(AtomicBool::new(false));
    let race_thread = match (
        env::var("MIRROR_EXEC_RPC").ok().filter(|s| !s.is_empty()),
        mirror::blocks::client(),
    ) {
        (Some(url), Some(client)) => {
            let heads = Arc::clone(&heads);
            let feed_hi = Arc::clone(&feed_hi);
            let stop = Arc::clone(&race_stop);
            let race_tx = tx.clone();
            Some(std::thread::spawn(move || {
                mirror::blocks::run_race(
                    &client,
                    &url,
                    || heads.snapshot().0,
                    &feed_hi,
                    &stop,
                    RACE_DEPTH,
                    Duration::from_millis(20),
                    |frame| {
                        let now = Instant::now();
                        let _ = race_tx.send(LiveMsg {
                            arrival: now,
                            parsed_at: now,
                            ordinal: 0,
                            gap_ns: 0,
                            frames: vec![frame],
                            first_byte: now,
                        });
                    },
                );
            }))
        }
        _ => None,
    };
    if mirror::affinity::cpu_count() >= 4 {
        mirror::affinity::pin_helpers();
        let n = mirror::affinity::cpu_count().saturating_sub(3).max(1);
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .thread_name(|i| format!("rayon-{i}"))
            .spawn_handler(|thread| {
                std::thread::Builder::new()
                    .name(thread.name().unwrap_or("rayon").to_string())
                    .spawn(move || {
                        mirror::affinity::pin_helpers();
                        thread.run();
                    })?;
                Ok(())
            })
            .build_global();
    }
    let worker_heads = Arc::clone(&heads);
    let worker = std::thread::spawn(move || {
        if mirror::affinity::cpu_count() >= 2 {
            mirror::affinity::pin_current_cpu(0);
        }
        let heads = worker_heads;
        let mut recs: Vec<LiveRec> = Vec::new();
        let mut rows: Vec<TapeRow> = Vec::new();
        let mut last_seq = 0u64;
        let mut skipped_stale = 0u64;
        let mut coalesced = 0u64;
        let mut frames_dropped = 0u64;
        let mut msgs = 0u64;
        let mut duplicates = 0u64;
        let mut dedupe = mirror::blocks::Dedupe::new(DEDUPE_WINDOW);
        let mut roster = roster;
        let mut state = state;
        state.apply_control_file(persist.as_deref());
        let fills_path = persist
            .as_ref()
            .map(|p| mirror::fills::fills_path_beside_state(p));
        let burns_file = persist.as_ref().map(|p| burns_path_beside_state(p));
        let burns = std::sync::Arc::new(std::sync::Mutex::new(Burns::load(burns_file.as_deref())));
        roster.apply_burns(&burns.lock().unwrap());
        let worker_burns = Arc::clone(&burns);
        if let Some(path) = roster_watch.as_deref() {
            if let Ok(fresh) = load_roster(Some(path)) {
                roster.reload_cfgs(fresh);
                roster.apply_burns(&worker_burns.lock().unwrap());
            }
        }
        let control = Arc::new(ControlFlag::default());
        let (roster_tx, roster_rx) = std::sync::mpsc::channel::<Roster>();
        let stop = Arc::new(AtomicBool::new(false));
        let watcher = spawn_control_watcher(
            persist.clone(),
            roster_watch.clone(),
            Arc::clone(&control),
            roster_tx,
            Arc::clone(&stop),
        );
        let (io, io_thread) = match spawn_io(live_tape.as_deref(), persist.as_deref()) {
            Ok((sink, handle)) => (sink, Some(handle)),
            Err(_) => (IoSink::disabled(), None),
        };
        let mut idx = WarmIndex::default();
        let mut curves = CurveBook::default();
        let dual = DualPath::from_env();
        if let Some(dual) = dual.as_ref() {
            if let Some(words) = dual.ff49_words(None) {
                mirror::ff49::note_boot(
                    &mut idx,
                    words.slot2,
                    words.slot7,
                    words.slot15,
                    words.balance,
                );
            }
        }
        if let Some(poller) = dual.clone() {
            let cache = Arc::clone(&heads);
            std::thread::spawn(move || loop {
                mirror::affinity::pin_helpers();
                let (exec, seq) = poller.poll_heads();
                cache.store(exec, seq);
                std::thread::sleep(Duration::from_millis(100));
            });
        }
        let wallet = Arc::new(Mutex::new(load_pool_from_env()));
        let book_file = persist.as_ref().map(|p| book_path_beside_state(p));
        let balances_file = persist.as_ref().map(|p| balances_path_beside_state(p));
        let loaded = book_file
            .as_ref()
            .and_then(|p| BookState::load(p).ok())
            .unwrap_or_default();
        let (saved_nonce, loaded_open, loaded_inv) = loaded.into_live();
        if let Some(path) = &book_file {
            if path.metadata().map(|m| m.len()).unwrap_or(0) > BOOK_FULL_LOAD_MAX {
                let _ = BookState::from_live(saved_nonce, &loaded_open, &loaded_inv).save(path);
            }
        }
        let delegate: Option<Address> = env::var("MIRROR_DELEGATE")
            .ok()
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse().ok());
        let execute_as_eoa = {
            let eoa = wallet
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|(pool, _)| pool.pair(0).map(|(a, _)| a));
            let code = eoa.and_then(|a| dual.as_ref().and_then(|d| d.code_at(a)));
            let on = mirror::delegate::decide_self_call(delegate, code.as_deref());
            if on {
                if let Some((pool, _)) = wallet.lock().unwrap().as_mut() {
                    pool.set_execute_as_eoa(0, true);
                }
            }
            on
        };
        let nonce_ready = {
            let addr = wallet
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|(pool, _)| pool.pair(0).map(|(a, _)| a));
            match addr {
                None => true,
                Some(addr) => {
                    let chain = dual.as_ref().and_then(|d| d.pending_nonce(addr));
                    let env_set = env::var("MIRROR_NONCE").is_ok();
                    let decision = mirror::delegate::boot_nonce(
                        execute_as_eoa,
                        chain,
                        saved_nonce,
                        env_set,
                        dual.is_some(),
                    );
                    if let Some(n) = decision.nonce {
                        if let Some((pool, _)) = wallet.lock().unwrap().as_mut() {
                            pool.set_nonce(0, n);
                        }
                    }
                    decision.arm
                }
            }
        };
        let open = Arc::new(Mutex::new(loaded_open));
        stamp_proportion_tps(&open, &roster);
        let inventory = Arc::new(Mutex::new(loaded_inv));
        let mut queued: Vec<EngineCmd> = Vec::new();
        let (send_tx, send_rx) = std::sync::mpsc::sync_channel::<SendMsg>(8);
        // One Arm in flight at a time: the worker sets it, the send thread clears it.
        let arm_in_flight = Arc::new(AtomicBool::new(false));
        let send_arm_in_flight = Arc::clone(&arm_in_flight);
        let spin_window = spin_window();
        let (burns_tx, burns_rx) = std::sync::mpsc::sync_channel::<(Address, Address)>(64);
        let send_wallet = Arc::clone(&wallet);
        let send_open = Arc::clone(&open);
        let send_inv = Arc::clone(&inventory);
        let send_book = book_file.clone();
        let send_path = dual.clone().map(SendPath::from_dual);
        let send_io = io.clone();
        let send_thread = std::thread::spawn(move || {
            if mirror::affinity::cpu_count() >= 2 {
                mirror::affinity::pin_current_cpu(1);
            }
            let Some(sender) = send_path else {
                return;
            };
            let t_warm = Instant::now();
            sender.warm();
            let mut last_warm_ns = t_warm.elapsed().as_nanos() as u64;
            let mut last_warm = Instant::now();
            let mut last_recv_after: &'static str = "warm";
            let mut spin_until: Option<Instant> = None;
            loop {
                // Armed: a fire may land any microsecond. Spin on try_recv instead of
                // paying the ~100 µs futex wake at hand-off. Otherwise park until the
                // next message or the absolute warm deadline.
                let (next, spinning) = match spin_until.take() {
                    Some(deadline) => {
                        let mut got = None;
                        while Instant::now() < deadline {
                            match send_rx.try_recv() {
                                Ok(m) => {
                                    got = Some(Ok(m));
                                    break;
                                }
                                Err(std::sync::mpsc::TryRecvError::Empty) => std::hint::spin_loop(),
                                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                    got =
                                        Some(Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
                                    break;
                                }
                            }
                        }
                        match got {
                            Some(r) => (r, true),
                            None => continue,
                        }
                    }
                    None => (
                        send_rx.recv_timeout(warm_wait(last_warm, Instant::now())),
                        false,
                    ),
                };
                match next {
                    Ok(SendMsg::Arm { at }) => {
                        send_arm_in_flight.store(false, Ordering::Release);
                        spin_until = spin_deadline(at, spin_window, Instant::now());
                        last_recv_after = "arm";
                    }
                    Ok(SendMsg::Fire(mut pending)) => {
                        let send_wait_ns = pending.handed_off.elapsed().as_nanos() as u64;
                        let recv_after = if spinning { "spin" } else { last_recv_after };
                        let submitted = sender.submit(&pending.raw);
                        let result = submitted.for_book();
                        {
                            let mut row = TapeRow::dual_path(
                                pending.our_hash,
                                recv_after,
                                send_wait_ns,
                                last_warm_ns,
                                result.t_post_start_ns,
                                result.t_seq_done_ns,
                                result.t_exec_done_ns,
                                result.exec_ok,
                                result.sequencer_ok,
                            );
                            row.venue = pending.venue;
                            row.token = pending.token;
                            row.leader = pending.leader;
                            row.t_seq_write_ns = Some(result.t_seq_write_ns);
                            row.t_exec_write_ns = Some(result.t_exec_write_ns);
                            row.exec_err = result.exec_err.clone();
                            row.sequencer_err = result.sequencer_err.clone();
                            row.seq_peer = result.seq_peer.clone();
                            row.seq_hedge_peer = result.seq_hedge_peer.clone();
                            row.seq_hedge_ok = result.seq_hedge_ok;
                            row.send_via = Some(submitted.via.as_str());
                            if let Some(br) = &submitted.br {
                                row.br_ok = Some(br.ok);
                                row.br_err = br.err.clone();
                                row.t_br_write_ns = Some(br.t_write_ns);
                                row.t_br_done_ns = Some(br.t_done_ns);
                            }
                            send_io.tape(row);
                        }
                        let packed =
                            pending.packed_sell.is_some() || pending.packed_sell_rx.is_some();
                        if packed {
                            let sell = pending
                                .packed_sell
                                .take()
                                .or_else(|| {
                                    pending
                                        .packed_sell_rx
                                        .take()
                                        .and_then(|rx| rx.recv_timeout(Duration::from_secs(2)).ok())
                                })
                                .unwrap_or_default();
                            let sell_hash = if sell.is_empty() {
                                None
                            } else {
                                signed_hash(&sell)
                            };
                            let keep_buy = keep_buy_position(&result);
                            let sell_res = if keep_buy && !sell.is_empty() {
                                let submitted = sender.submit(&sell);
                                let sell_res = submitted.for_book();
                                {
                                    let mut row = TapeRow::dual_path(
                                        sell_hash,
                                        recv_after,
                                        send_wait_ns,
                                        last_warm_ns,
                                        sell_res.t_post_start_ns,
                                        sell_res.t_seq_done_ns,
                                        sell_res.t_exec_done_ns,
                                        sell_res.exec_ok,
                                        sell_res.sequencer_ok,
                                    );
                                    row.venue = pending.venue;
                                    row.token = pending.token;
                                    row.leader = pending.leader;
                                    row.t_seq_write_ns = Some(sell_res.t_seq_write_ns);
                                    row.t_exec_write_ns = Some(sell_res.t_exec_write_ns);
                                    row.exec_err = sell_res.exec_err.clone();
                                    row.sequencer_err = sell_res.sequencer_err.clone();
                                    row.seq_peer = sell_res.seq_peer.clone();
                                    row.seq_hedge_peer = sell_res.seq_hedge_peer.clone();
                                    row.seq_hedge_ok = sell_res.seq_hedge_ok;
                                    row.send_via = Some(submitted.via.as_str());
                                    if let Some(br) = &submitted.br {
                                        row.br_ok = Some(br.ok);
                                        row.br_err = br.err.clone();
                                        row.t_br_write_ns = Some(br.t_write_ns);
                                        row.t_br_done_ns = Some(br.t_done_ns);
                                    }
                                    send_io.tape(row);
                                }
                                Some(sell_res)
                            } else {
                                None
                            };
                            {
                                let mut w = send_wallet.lock().unwrap();
                                if let Some((pool, _)) = w.as_mut() {
                                    if pending.hold_packed_sell && sell.is_empty() {
                                        apply_packed_buy_hold(pool, pending.claim_index, &result);
                                    } else {
                                        apply_packed_results(
                                            pool,
                                            pending.claim_index,
                                            &result,
                                            sell_res.as_ref(),
                                        );
                                    }
                                }
                            }
                            if !keep_buy {
                                if let Some(h) = pending.our_hash {
                                    send_open.lock().unwrap().drop_our_hash(h);
                                } else {
                                    send_open
                                        .lock()
                                        .unwrap()
                                        .drop_in_flight(pending.claim_index);
                                }
                            } else if let Some(sell_res) = sell_res.as_ref() {
                                if let (Some(h), Some(nonce)) =
                                    (pending.our_hash, signed_nonce(&pending.raw))
                                {
                                    let mut book = send_open.lock().unwrap();
                                    if let Some(row) = book.positions.iter_mut().find(|p| {
                                        p.our_hash == Some(h)
                                            || (p.our_hash.is_none()
                                                && p.wallet_index == pending.claim_index
                                                && !p.fill_known)
                                    }) {
                                        row.note_outstanding(
                                            h,
                                            nonce,
                                            OutKind::Entry,
                                            unix_now_secs(),
                                        );
                                    }
                                }
                                if dualpath_undo_bag(sell_res) {
                                    let mut book = send_open.lock().unwrap();
                                    if let Some(token) = pending.token {
                                        if let Some(pos) = book.matching_mut(pending.leader, token)
                                        {
                                            apply_sell_dualpath_undo(pos, sell_res, &sell);
                                        }
                                    }
                                    send_io.tape(TapeRow::our_exit(
                                        sell_hash.unwrap_or_default(),
                                        pending.our_hash,
                                        pending.venue,
                                        pending.token,
                                        pending.leader,
                                        false,
                                    ));
                                } else if let (Some(h), Some(nonce)) =
                                    (sell_hash, signed_nonce(&sell))
                                {
                                    let mut book = send_open.lock().unwrap();
                                    if let Some(row) = pending
                                        .token
                                        .and_then(|t| book.matching_mut(pending.leader, t))
                                    {
                                        row.note_outstanding(
                                            h,
                                            nonce,
                                            OutKind::Exit {
                                                amount: row.amount,
                                                close: true,
                                            },
                                            unix_now_secs(),
                                        );
                                        row.pending_exit = Some(h);
                                        row.pending_exit_close = true;
                                    }
                                }
                            } else if keep_buy {
                                if let (Some(h), Some(nonce)) =
                                    (pending.our_hash, signed_nonce(&pending.raw))
                                {
                                    let mut book = send_open.lock().unwrap();
                                    if let Some(row) = book.positions.iter_mut().find(|p| {
                                        p.our_hash == Some(h)
                                            || (p.our_hash.is_none()
                                                && p.wallet_index == pending.claim_index
                                                && !p.fill_known)
                                    }) {
                                        row.note_outstanding(
                                            h,
                                            nonce,
                                            OutKind::Entry,
                                            unix_now_secs(),
                                        );
                                    }
                                }
                            }
                            heal_nonce(&send_wallet, &sender, pending.claim_index);
                        } else if matches!(pending.kind, SendKind::Approve | SendKind::Sweep) {
                            let paired = pending.follow.is_some();
                            let follow_raw = pending.follow.take();
                            let primary_kept = classify_send(&result).0 == NonceAction::Commit;
                            let follow_submit = if paired && primary_kept {
                                follow_raw.as_deref().map(|raw| sender.submit(raw))
                            } else {
                                None
                            };
                            let follow_res = follow_submit.as_ref().map(|s| s.for_book());
                            if let Some(res) = follow_res.as_ref() {
                                let hash = follow_raw.as_deref().and_then(signed_hash);
                                let mut row = TapeRow::dual_path(
                                    hash,
                                    recv_after,
                                    send_wait_ns,
                                    last_warm_ns,
                                    res.t_post_start_ns,
                                    res.t_seq_done_ns,
                                    res.t_exec_done_ns,
                                    res.exec_ok,
                                    res.sequencer_ok,
                                );
                                row.venue = pending.venue;
                                row.token = pending.token;
                                row.leader = pending.leader;
                                row.exec_err = res.exec_err.clone();
                                row.sequencer_err = res.sequencer_err.clone();
                                if let Some(submitted) = follow_submit.as_ref() {
                                    row.send_via = Some(submitted.via.as_str());
                                    if let Some(br) = &submitted.br {
                                        row.br_ok = Some(br.ok);
                                        row.br_err = br.err.clone();
                                        row.t_br_write_ns = Some(br.t_write_ns);
                                        row.t_br_done_ns = Some(br.t_done_ns);
                                    }
                                }
                                send_io.tape(row);
                            }
                            let approved = {
                                let mut w = send_wallet.lock().unwrap();
                                w.as_mut()
                                    .map(|(pool, _)| {
                                        apply_owner_follow(
                                            pool,
                                            pending.claim_index,
                                            &result,
                                            follow_res.as_ref(),
                                            paired,
                                        )
                                    })
                                    .unwrap_or(false)
                            };
                            if approved {
                                if let Some(tok) = pending.token {
                                    mirror::fire::note_approved(tok);
                                }
                            }
                            heal_nonce(&send_wallet, &sender, pending.claim_index);
                        } else {
                            let keep_buy = keep_buy_position(&result);
                            let undo_bag = dualpath_undo_bag(&result);
                            let ok = {
                                let mut w = send_wallet.lock().unwrap();
                                w.as_mut().map(|(pool, _)| match pending.kind {
                                    SendKind::Buy | SendKind::Add => {
                                        apply_send_result(pool, pending.claim_index, result.clone())
                                    }
                                    SendKind::Sell { .. } => {
                                        apply_exit_result(pool, pending.claim_index, result.clone())
                                    }
                                    SendKind::Approve | SendKind::Sweep => false,
                                })
                            };
                            heal_nonce(&send_wallet, &sender, pending.claim_index);
                            // Anything the chain may still land is owed an answer:
                            // a receipt, or the mined nonce passing ours. The book
                            // moves on that answer, never on the HTTP ack.
                            let may_land = match pending.kind {
                                SendKind::Buy => keep_buy,
                                SendKind::Add | SendKind::Sell { .. } => !undo_bag,
                                SendKind::Approve | SendKind::Sweep => false,
                            };
                            if may_land {
                                if let (Some(h), Some(nonce)) =
                                    (pending.our_hash, signed_nonce(&pending.raw))
                                {
                                    let mut book = send_open.lock().unwrap();
                                    let row = match pending.kind {
                                        SendKind::Buy => book.positions.iter_mut().find(|p| {
                                            p.our_hash == Some(h)
                                                || (p.our_hash.is_none()
                                                    && p.wallet_index == pending.claim_index
                                                    && !p.fill_known)
                                        }),
                                        SendKind::Add | SendKind::Sell { .. } => pending
                                            .token
                                            .and_then(|t| book.matching_mut(pending.leader, t)),
                                        SendKind::Approve | SendKind::Sweep => None,
                                    };
                                    if let Some(row) = row {
                                        let kind = match pending.kind {
                                            SendKind::Buy => OutKind::Entry,
                                            SendKind::Add => OutKind::Add,
                                            // The slice booked at sign time is the amount
                                            // this hash sells; the timer dump carries none.
                                            SendKind::Sell { close } => OutKind::Exit {
                                                amount: row
                                                    .pending
                                                    .map(|f| f.num)
                                                    .filter(|a| !a.is_zero())
                                                    .unwrap_or(pending.sold_delta),
                                                close,
                                            },
                                            SendKind::Approve | SendKind::Sweep => OutKind::Entry,
                                        };
                                        row.note_outstanding(h, nonce, kind, unix_now_secs());
                                    }
                                }
                            }
                            match pending.kind {
                                SendKind::Buy if !keep_buy => {
                                    if let Some(h) = pending.our_hash {
                                        send_open.lock().unwrap().drop_our_hash(h);
                                    } else {
                                        send_open
                                            .lock()
                                            .unwrap()
                                            .drop_in_flight(pending.claim_index);
                                    }
                                }
                                SendKind::Add => {
                                    if undo_bag {
                                        if let (Some(h), Some(token)) =
                                            (pending.our_hash, pending.token)
                                        {
                                            send_open.lock().unwrap().clear_pending_fill(
                                                pending.leader,
                                                token,
                                                h,
                                            );
                                        }
                                    }
                                }
                                SendKind::Sell { close } => {
                                    // A sell is not a sale until its receipt says so.
                                    // Accepted and Unknown both park the hash for the
                                    // sidecar; only a proven-dead raw rewinds here.
                                    let mut book = send_open.lock().unwrap();
                                    if undo_bag {
                                        if let Some(token) = pending.token {
                                            if let Some(pos) =
                                                book.matching_mut(pending.leader, token)
                                            {
                                                apply_sell_dualpath_undo(
                                                    pos,
                                                    &result,
                                                    &pending.raw,
                                                );
                                            }
                                        }
                                        send_io.tape(TapeRow::our_exit(
                                            pending.our_hash.unwrap_or_default(),
                                            pending.entry_hash,
                                            pending.venue,
                                            pending.token,
                                            pending.leader,
                                            false,
                                        ));
                                    } else if let Some(token) = pending.token {
                                        if let Some(pos) = book.matching_mut(pending.leader, token)
                                        {
                                            pos.pending_exit = pending.our_hash;
                                            pos.pending_exit_close = close;
                                            if ok == Some(true) {
                                                pos.rejected_max_fee_wei = 0;
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        if let Some(path) = &send_book {
                            let nonce = send_wallet
                                .lock()
                                .unwrap()
                                .as_ref()
                                .map(|(p, _)| p.nonce(pending.claim_index))
                                .unwrap_or(0);
                            persist_book(path, nonce, send_open.as_ref(), send_inv.as_ref());
                        }
                        last_recv_after = "post";
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        let t_warm = Instant::now();
                        sender.warm();
                        last_warm_ns = t_warm.elapsed().as_nanos() as u64;
                        last_warm = Instant::now();
                        last_recv_after = "warm";
                        let bumped = heal_nonce(&send_wallet, &sender, 0);
                        if bumped == Some(true) {
                            if let Some(path) = &send_book {
                                let nonce = send_wallet
                                    .lock()
                                    .unwrap()
                                    .as_ref()
                                    .map(|(p, _)| p.nonce(0))
                                    .unwrap_or(0);
                                persist_book(path, nonce, send_open.as_ref(), send_inv.as_ref());
                            }
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
        let boot_arm = !state.shadow && dual.is_some() && nonce_ready;
        if boot_arm {
            let delayed: Vec<Position> = open
                .lock()
                .unwrap()
                .positions
                .iter()
                .filter(|p| {
                    p.delayed_sell.as_ref().is_some_and(|s| !s.is_empty())
                        && !p.claimed
                        && !p.amount.saturating_sub(p.sold).is_zero()
                })
                .cloned()
                .collect();
            for p in delayed {
                if let Some(raw) = p.delayed_sell.as_ref() {
                    if let Some(n) = signed_nonce(raw) {
                        if let Some((pool, _)) = wallet.lock().unwrap().as_mut() {
                            pool.restore_held_sell_slot(p.wallet_index, n);
                        }
                    }
                }
                post_delayed_packed_sell(&p, "DelayedSell", &open, &send_tx, &io);
            }
        }
        let vault = VaultVenue;
        let gmgn = GmgnVenue;
        let e492 = E492Venue;
        let pons = PonsVenue;
        let ur = UrVenue;
        let axiom = mirror::axiom::AxiomVenue;
        let instant = InstantVenue;
        let x39 = mirror::x39::X39Venue;
        let sigma = mirror::sigma::SigmaVenue;
        let ff49 = mirror::ff49::Ff49Venue;
        let patched = PatchedVenue;
        let v2 = V2RouterVenue;
        let misc = mirror::misc_swap::MiscSwap;
        // Decode fold matches `replay::default_venues`. Vault first. PatchedVenue is last:
        // claims nothing; sidecar `venue_of(Patched)` needs it to encode
        // receipt-derived `executeResolve` sells.
        #[rustfmt::skip]
        let venues: [&dyn Venue; 13] = [
            &vault, &gmgn, &e492, &pons, &ur, &axiom, &instant, &x39, &sigma, &ff49, &v2, &misc, &patched,
        ];
        let exit_stop = Arc::clone(&stop);
        let exit_open = Arc::clone(&open);
        let exit_wallet = Arc::clone(&wallet);
        let exit_dual = dual.clone();
        let exit_tx = send_tx.clone();
        let exit_tape = io.clone();
        let exit_balances = balances_file.clone();
        let exit_book = book_file.clone();
        let exit_burns = Arc::clone(&burns);
        let exit_burns_file = burns_file.clone();
        let exit_inv = Arc::clone(&inventory);
        let exit_heads = Arc::clone(&heads);
        // Same arming as the worker's exits: `paused` gates entries only (`decide`),
        // never exits — a paused box still closes what it holds. This used to fold
        // in the boot-time `state.paused`, which is the *state.json* flag, not the
        // live control file: a box booted paused had a dead exit thread until restart.
        let exit_armed = !state.shadow && dual.is_some() && nonce_ready;
        // Per-leader TP floor for the exit sidecar; the worker refreshes it on reload.
        let floors: Arc<Mutex<HashMap<Address, u32>>> = Arc::new(Mutex::new(roster.floors()));
        let exit_floors = Arc::clone(&floors);
        let exit_thread = std::thread::spawn(move || {
            mirror::affinity::pin_helpers();
            let Some(rpc) = exit_dual else {
                return;
            };
            let vault = VaultVenue;
            let e492 = E492Venue;
            let gmgn = GmgnVenue;
            let pons = PonsVenue;
            let ur = UrVenue;
            let axiom = mirror::axiom::AxiomVenue;
            let instant = InstantVenue;
            let x39 = mirror::x39::X39Venue;
            let sigma = mirror::sigma::SigmaVenue;
            let ff49 = mirror::ff49::Ff49Venue;
            let patched = PatchedVenue;
            let v2 = V2RouterVenue;
            let misc = mirror::misc_swap::MiscSwap;
            let mut heap = TimerHeap::default();
            let mut inventory = InventoryBook::default();
            #[rustfmt::skip]
            let venues: [&dyn Venue; 13] = [
                &vault, &gmgn, &e492, &pons, &ur, &axiom, &instant, &x39, &sigma, &ff49, &v2, &misc, &patched,
            ];
            let mut never_seen: HashMap<B256, u32> = HashMap::new();
            let mut ghost_seen: HashMap<(Address, Address), u32> = HashMap::new();
            // (leader, token) -> (received the window opened on, when).
            let mut fast_since: HashMap<(Address, Address), (alloy::primitives::U256, Instant)> =
                HashMap::new();
            let mut last_funding = Instant::now()
                .checked_sub(Duration::from_secs(15))
                .unwrap_or_else(Instant::now);
            let mut last_sweep = Instant::now()
                .checked_sub(Duration::from_secs(60))
                .unwrap_or_else(Instant::now);
            let mut quote_clock = QuoteClock::default();
            let mut quote_failed: std::collections::HashSet<B256> =
                std::collections::HashSet::new();
            while !exit_stop.load(Ordering::Relaxed) {
                let mut funding_dirty = false;
                // A receipt moved the book: save it this pass, not at the next send.
                let mut book_dirty = false;
                let snapshot = exit_open.lock().unwrap().positions.clone();
                // One mined-nonce read per wallet per pass, only while a hash
                // this pass polls has an Outstanding record. `latest > tx.nonce`
                // with no receipt is the only way a hash becomes NeverFilled.
                let mut latest_nonce: HashMap<usize, Option<u64>> = HashMap::new();
                for pos in &snapshot {
                    if !nonce_read_needed(pos) || latest_nonce.contains_key(&pos.wallet_index) {
                        continue;
                    }
                    let eoa = exit_wallet
                        .lock()
                        .unwrap()
                        .as_ref()
                        .and_then(|(pool, _)| pool.pair(pos.wallet_index))
                        .map(|(eoa, _)| eoa);
                    let n = eoa.and_then(|eoa| rpc.latest_nonce(eoa));
                    latest_nonce.insert(pos.wallet_index, n);
                }
                let mined = |pos: &Position| latest_nonce.get(&pos.wallet_index).copied().flatten();
                for pos in snapshot {
                    if pos.fill_known
                        && !pos.token.is_zero()
                        && !mirror::fire::token_approved(pos.token)
                    {
                        queue_eoa_inventory(
                            pos.token,
                            pos.wallet_index,
                            pos.venue,
                            pos.leader,
                            &exit_wallet,
                            &exit_tx,
                            &rpc,
                        );
                    }
                    if !pos.fill_known {
                        if let Some(hash) = pos.our_hash {
                            let dests = {
                                let guard = exit_wallet.lock().unwrap();
                                guard
                                    .as_ref()
                                    .and_then(|(pool, _)| {
                                        pool.pair(pos.wallet_index).map(|(eoa, swapper)| {
                                            mirror::delegate::fill_destinations(
                                                pool.executes_as_eoa(pos.wallet_index),
                                                eoa,
                                                swapper,
                                            )
                                        })
                                    })
                                    .unwrap_or_default()
                            };
                            let now = Instant::now();
                            let due =
                                pos.exit_mode == ExitMode::Timer && now >= deadline_of(&pos, now);
                            let body = rpc.get_receipt(hash);
                            let discovered = if pos.needs_mint_discover() {
                                body.as_deref().and_then(|b| discovered_fill(b, &dests))
                            } else {
                                None
                            };
                            let mut outcome = body
                                .as_deref()
                                .map(|body| parse_receipt(body, pos.token, &dests))
                                .unwrap_or(FillOutcome::Pending);
                            if let Some((_, amount)) = discovered {
                                outcome = FillOutcome::Filled { amount };
                            }
                            let block = body.as_deref().and_then(receipt_block);
                            if try_balance_of(pos.exit_mode, due, &outcome) && !pos.token.is_zero()
                            {
                                let bal = dests
                                    .iter()
                                    .find_map(|d| rpc.balance_of(pos.token, *d))
                                    .filter(|b| !b.is_zero());
                                outcome = match bal {
                                    Some(amount) => FillOutcome::Filled { amount },
                                    None if unfilled_is_never(pos.exit_mode, due, &outcome) => {
                                        FillOutcome::NeverFilled
                                    }
                                    None => FillOutcome::Pending,
                                };
                            }
                            let outcome = confirm_never(
                                &mut never_seen,
                                hash,
                                if matches!(outcome, FillOutcome::Pending) {
                                    resolve_pending(outcome, pos.outstanding_for(hash), mined(&pos))
                                } else {
                                    outcome
                                },
                            );
                            if outcome != FillOutcome::Pending {
                                let label = if outcome == FillOutcome::NeverFilled {
                                    "NeverFilled"
                                } else {
                                    "EntryRevert"
                                };
                                let (apply, named) = {
                                    let mut open = exit_open.lock().unwrap();
                                    match open.positions.iter_mut().find(|p| match pos.our_hash {
                                        Some(h) => p.our_hash == Some(h),
                                        None => {
                                            p.leader == pos.leader
                                                && p.token == pos.token
                                                && p.wallet_index == pos.wallet_index
                                        }
                                    }) {
                                        Some(p) => {
                                            p.note_settled(block);
                                            let named = if let Some((tok, _)) = discovered {
                                                p.token = tok;
                                                (p.venue == VenueId::Patched
                                                    && matches!(
                                                        outcome,
                                                        FillOutcome::Filled { .. }
                                                    ))
                                                .then_some((tok, p.wallet_index, p.leader))
                                            } else {
                                                None
                                            };
                                            (apply_outcome(p, &mut inventory, outcome), named)
                                        }
                                        None => (FillApply::Wait, None),
                                    }
                                };
                                if let Some((tok, idx, leader)) = named {
                                    if !mirror::fire::token_approved(tok) {
                                        queue_eoa_inventory(
                                            tok,
                                            idx,
                                            VenueId::Patched,
                                            leader,
                                            &exit_wallet,
                                            &exit_tx,
                                            &rpc,
                                        );
                                    }
                                }
                                book_dirty |= apply != FillApply::Wait;
                                if apply == FillApply::Drop {
                                    if let Some(h) = pos.our_hash {
                                        exit_open.lock().unwrap().drop_our_hash(h);
                                    } else {
                                        exit_open.lock().unwrap().drop_in_flight(pos.wallet_index);
                                    }
                                    if let Some((pool, _)) = exit_wallet.lock().unwrap().as_mut() {
                                        pool.release(pos.wallet_index);
                                    }
                                    tape_sidecar_decision(
                                        &exit_tape,
                                        label,
                                        hash,
                                        pos.our_hash,
                                        Some(pos.venue),
                                        Some(pos.token),
                                        pos.leader,
                                    );
                                } else if apply == FillApply::Marked {
                                    funding_dirty = true;
                                    if !pos.token.is_zero()
                                        && !mirror::fire::token_approved(pos.token)
                                    {
                                        queue_eoa_inventory(
                                            pos.token,
                                            pos.wallet_index,
                                            pos.venue,
                                            pos.leader,
                                            &exit_wallet,
                                            &exit_tx,
                                            &rpc,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    if !pos.pending_fills.is_empty() {
                        let dests = {
                            let guard = exit_wallet.lock().unwrap();
                            guard
                                .as_ref()
                                .and_then(|(pool, _)| {
                                    pool.pair(pos.wallet_index).map(|(eoa, swapper)| {
                                        mirror::delegate::fill_destinations(
                                            pool.executes_as_eoa(pos.wallet_index),
                                            eoa,
                                            swapper,
                                        )
                                    })
                                })
                                .unwrap_or_default()
                        };
                        for hash in pos.pending_fills.clone() {
                            let body = rpc.get_receipt(hash);
                            let outcome = body
                                .as_deref()
                                .map(|body| parse_receipt(body, pos.token, &dests))
                                .unwrap_or(FillOutcome::Pending);
                            let block = body.as_deref().and_then(receipt_block);
                            let outcome = confirm_never(
                                &mut never_seen,
                                hash,
                                resolve_pending(outcome, pos.outstanding_for(hash), mined(&pos)),
                            );
                            if outcome == FillOutcome::Pending {
                                continue;
                            }
                            let label = if outcome == FillOutcome::NeverFilled {
                                "NeverFilled"
                            } else {
                                "AddRevert"
                            };
                            let apply = {
                                let mut open = exit_open.lock().unwrap();
                                match open.positions.iter_mut().find(|p| match pos.our_hash {
                                    Some(h) => p.our_hash == Some(h),
                                    None => {
                                        p.leader == pos.leader
                                            && p.token == pos.token
                                            && p.wallet_index == pos.wallet_index
                                    }
                                }) {
                                    Some(p) => {
                                        p.note_settled(block);
                                        apply_add_outcome(p, &mut inventory, hash, outcome)
                                    }
                                    None => FillApply::Wait,
                                }
                            };
                            book_dirty |= apply != FillApply::Wait;
                            if apply == FillApply::AddFailed {
                                tape_sidecar_decision(
                                    &exit_tape,
                                    label,
                                    hash,
                                    pos.our_hash,
                                    Some(pos.venue),
                                    Some(pos.token),
                                    pos.leader,
                                );
                            } else if apply == FillApply::Marked {
                                funding_dirty = true;
                            }
                        }
                    }
                    if let Some(hash) = pos.pending_exit {
                        let body = rpc.get_receipt(hash);
                        let outcome = body
                            .as_deref()
                            .map(parse_inclusion)
                            .unwrap_or(FillOutcome::Pending);
                        let block = body.as_deref().and_then(receipt_block);
                        let record = pos.outstanding_for(hash).copied();
                        let outcome = confirm_never(
                            &mut never_seen,
                            hash,
                            resolve_pending(outcome, record.as_ref(), mined(&pos)),
                        );
                        if outcome != FillOutcome::Pending {
                            let close = pos.pending_exit_close;
                            let was_tp = pos.pending_tp;
                            let never = outcome == FillOutcome::NeverFilled;
                            let apply = {
                                let mut open = exit_open.lock().unwrap();
                                match open.positions.iter_mut().find(|p| match pos.our_hash {
                                    Some(h) => p.our_hash == Some(h),
                                    None => {
                                        p.leader == pos.leader
                                            && p.token == pos.token
                                            && p.wallet_index == pos.wallet_index
                                    }
                                }) {
                                    Some(p) => {
                                        p.note_settled(block);
                                        apply_pending_exit_outcome(p, outcome)
                                    }
                                    None => FillApply::Wait,
                                }
                            };
                            book_dirty |= apply != FillApply::Wait;
                            if apply == FillApply::Marked {
                                if close {
                                    let mut open = exit_open.lock().unwrap();
                                    let drop = open
                                        .positions
                                        .iter()
                                        .find(|p| match pos.our_hash {
                                            Some(h) => p.our_hash == Some(h),
                                            None => p.leader == pos.leader && p.token == pos.token,
                                        })
                                        .is_some_and(|p| p.should_drop_on_exit(true));
                                    if drop {
                                        if let Some(h) = pos.our_hash {
                                            open.drop_our_hash(h);
                                        } else {
                                            open.drop_matching(pos.leader, pos.token);
                                        }
                                    } else if let Some(live) =
                                        open.positions.iter_mut().find(|p| match pos.our_hash {
                                            Some(h) => p.our_hash == Some(h),
                                            None => p.leader == pos.leader && p.token == pos.token,
                                        })
                                    {
                                        live.pending_exit_close = false;
                                    }
                                }
                                exit_tape.tape(TapeRow::our_exit(
                                    hash,
                                    pos.our_hash,
                                    Some(pos.venue),
                                    Some(pos.token),
                                    pos.leader,
                                    true,
                                ));
                            } else if apply == FillApply::AddFailed {
                                // The sale did not happen; the bag is still ours.
                                // Row it as what it was, then sell again at the
                                // floor. `refire_exit` bounds this.
                                tape_sidecar_decision(
                                    &exit_tape,
                                    if never { "NeverFilled" } else { "ExitRevert" },
                                    hash,
                                    pos.our_hash,
                                    Some(pos.venue),
                                    Some(pos.token),
                                    pos.leader,
                                );
                                if exit_armed {
                                    let live = exit_open
                                        .lock()
                                        .unwrap()
                                        .positions
                                        .iter()
                                        .find(|p| match pos.our_hash {
                                            Some(h) => p.our_hash == Some(h),
                                            None => {
                                                p.leader == pos.leader
                                                    && p.token == pos.token
                                                    && p.wallet_index == pos.wallet_index
                                            }
                                        })
                                        .cloned();
                                    let (amount, close) =
                                        record.as_ref().and_then(exit_of).unwrap_or((
                                            pos.pending.map(|f| f.num).unwrap_or_default(),
                                            close,
                                        ));
                                    if let Some(live) = live {
                                        if let Some(again) = refire_exit(&live, amount, close) {
                                            sidecar_fire_exit(
                                                &exit_wallet,
                                                &exit_open,
                                                &exit_tx,
                                                &exit_tape,
                                                &venues,
                                                &live,
                                                &again,
                                                was_tp,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let filled = exit_open
                        .lock()
                        .unwrap()
                        .positions
                        .iter()
                        .find(|p| match pos.our_hash {
                            Some(h) => p.our_hash == Some(h),
                            None => {
                                p.leader == pos.leader
                                    && p.token == pos.token
                                    && p.wallet_index == pos.wallet_index
                            }
                        })
                        .cloned();
                    if let Some(p) = filled {
                        if p.exit_mode.uses_timer_heap()
                            && p.fill_known
                            && p.hold_secs > 0
                            && !p.token.is_zero()
                            && !heap.contains(p.leader, p.token)
                            && !p.claimed
                            && p.pending_exit.is_none()
                        {
                            heap.push(TimerJob {
                                deadline: deadline_of(&p, Instant::now()),
                                wallet_index: p.wallet_index,
                                entry_hash: p.our_hash,
                                venue: Some(p.venue),
                                token: p.token,
                                leader: p.leader,
                            });
                        } else if exit_armed {
                            if let Some(pending) = pending_exit_after_fill(&p) {
                                let quoted = mirror::sign::cached_max_fee_per_gas();
                                if !sell_quote_clears_reject(p.rejected_max_fee_wei, quoted) {
                                    if quoted.is_none() {
                                        tape_gas_budget(&exit_tape, &p);
                                    }
                                } else {
                                    sidecar_fire_exit(
                                        &exit_wallet,
                                        &exit_open,
                                        &exit_tx,
                                        &exit_tape,
                                        &venues,
                                        &p,
                                        &pending,
                                        false,
                                    );
                                }
                            }
                        }
                    }
                    if pos.fill_known && exit_armed && mirror::fire::token_approved(pos.token) {
                        let live = exit_open
                            .lock()
                            .unwrap()
                            .positions
                            .iter()
                            .find(|p| match pos.our_hash {
                                Some(h) => p.our_hash == Some(h),
                                None => {
                                    p.leader == pos.leader
                                        && p.token == pos.token
                                        && p.wallet_index == pos.wallet_index
                                }
                            })
                            .cloned();
                        if let Some(p) = live {
                            if p.pending_exit.is_none() {
                                if let Some(pending) = pending_exit_after_fill(&p) {
                                    sidecar_fire_exit(
                                        &exit_wallet,
                                        &exit_open,
                                        &exit_tx,
                                        &exit_tape,
                                        &venues,
                                        &p,
                                        &pending,
                                        false,
                                    );
                                }
                            }
                        }
                    }
                }
                if exit_armed {
                    while let Ok((leader, token)) = burns_rx.try_recv() {
                        let mut g = exit_burns.lock().unwrap();
                        g.insert(leader, token);
                        if let Some(path) = &exit_burns_file {
                            let snap = g.clone();
                            drop(g);
                            let _ = snap.save(path);
                        }
                    }
                    let job_row = |p: &Position, job: &TimerJob| {
                        p.leader == job.leader
                            && p.token == job.token
                            && (job.entry_hash.is_none() || p.our_hash == job.entry_hash)
                    };
                    {
                        let open = exit_open.lock().unwrap();
                        let _ = heap.drain_stale(|job| {
                            match open.positions.iter().find(|p| job_row(p, job)) {
                                None => true,
                                Some(p) => {
                                    p.claimed
                                        || p.pending_exit.is_some()
                                        || p.amount.saturating_sub(p.sold).is_zero()
                                }
                            }
                        });
                    }
                    for job in heap.pop_due(Instant::now()) {
                        let stale = {
                            let open = exit_open.lock().unwrap();
                            match open.positions.iter().find(|p| job_row(p, &job)) {
                                None => true,
                                Some(p) => {
                                    p.claimed
                                        || p.pending_exit.is_some()
                                        || p.amount.saturating_sub(p.sold).is_zero()
                                }
                            }
                        };
                        if stale {
                            continue;
                        }
                        let signed = {
                            let open = exit_open.lock().unwrap();
                            let Some(p) = open.positions.iter().find(|p| job_row(p, &job)).cloned()
                            else {
                                continue;
                            };
                            drop(open);
                            let mut w = exit_wallet.lock().unwrap();
                            w.as_mut().and_then(|(pool, signers)| {
                                let venue = venue_of(p.venue, &venues)?;
                                Some(prepare_sell(
                                    &p,
                                    p.amount.saturating_sub(p.sold),
                                    venue,
                                    pool,
                                    signers,
                                    p.exit_min_out,
                                ))
                            })
                        };
                        match signed {
                            Some(Err(SkipReason::GasBudget)) => {
                                if let Some(p) = exit_open
                                    .lock()
                                    .unwrap()
                                    .positions
                                    .iter()
                                    .find(|p| job_row(p, &job))
                                {
                                    tape_gas_budget(&exit_tape, p);
                                }
                                // Due again in a block, not next pass: the fee quote
                                // will not have changed in 10 ms.
                                let mut job = job;
                                job.deadline = Instant::now() + Duration::from_millis(100);
                                heap.push(job);
                            }
                            Some(Err(SkipReason::InFlight)) | None => {
                                heap.push(job);
                            }
                            Some(Ok((raw, claim))) => {
                                let mut remaining = alloy::primitives::U256::ZERO;
                                let abort = {
                                    let mut open = exit_open.lock().unwrap();
                                    match open.positions.iter_mut().find(|p| job_row(p, &job)) {
                                        Some(p)
                                            if !p.claimed
                                                && p.pending_exit.is_none()
                                                && !p.amount.saturating_sub(p.sold).is_zero() =>
                                        {
                                            remaining = p.amount.saturating_sub(p.sold);
                                            p.sold = p.sold.saturating_add(remaining);
                                            p.pending = Some(Fraction {
                                                num: remaining,
                                                den: alloy::primitives::U256::from(1),
                                            });
                                            p.claimed = true;
                                            false
                                        }
                                        _ => true,
                                    }
                                };
                                if abort {
                                    if let Some((pool, _)) = exit_wallet.lock().unwrap().as_mut() {
                                        pool.unreserve(claim.index);
                                    }
                                    continue;
                                }
                                let sell_hash = recover_one(&raw).map(|t| t.tx_hash);
                                if !hand_off_exit(
                                    &exit_tx,
                                    claim.index,
                                    raw,
                                    sell_hash,
                                    job.venue,
                                    Some(job.token),
                                    job.leader,
                                    job.entry_hash,
                                    true,
                                    remaining,
                                ) {
                                    if let Some((pool, _)) = exit_wallet.lock().unwrap().as_mut() {
                                        pool.unreserve(claim.index);
                                    }
                                    {
                                        let mut open = exit_open.lock().unwrap();
                                        if let Some(p) =
                                            open.positions.iter_mut().find(|p| job_row(p, &job))
                                        {
                                            p.sold = p.sold.saturating_sub(remaining);
                                            p.pending = None;
                                            p.claimed = false;
                                        }
                                    }
                                    heap.push(job);
                                }
                            }
                            Some(Err(_)) => {
                                heap.push(job);
                            }
                        }
                    }
                }
                // Lane A sidecar mark: `eth_call` our own exit calldata from the
                // EOA (exec only) and dump on TP/SL. Any bag we can sell, we can
                // mark — every venue, pool tokens, pre-boot launches, graduated
                // curves via `executeResolve`. Off the fire path; ≤1 quote per row
                // per block. The worker's same-block CPMM mark races it; the wallet
                // reservation makes the loser `InFlight`.
                if exit_armed {
                    let now = Instant::now();
                    let rows: Vec<Position> = exit_open
                        .lock()
                        .unwrap()
                        .positions
                        .iter()
                        .filter(|p| quote_gate(p) || proportion_tp_gate(p))
                        .cloned()
                        .collect();
                    quote_clock.retain_rows(&rows);
                    for p in rows {
                        let key = quote_key(&p);
                        if !quote_clock.due(key, now, QUOTE_GAP) {
                            continue;
                        }
                        let Some((eoa, swapper, as_eoa)) = exit_wallet
                            .lock()
                            .unwrap()
                            .as_ref()
                            .and_then(|(pool, _)| {
                                pool.pair(p.wallet_index).map(|(eoa, swapper)| {
                                    (eoa, swapper, pool.executes_as_eoa(p.wallet_index))
                                })
                            })
                        else {
                            continue;
                        };
                        let ctx = mirror::delegate::execute_ctx(eoa, swapper, as_eoa);
                        let rem = p.amount.saturating_sub(p.sold);
                        let tp = proportion_tp_gate(&p);
                        let quote_amt = if tp {
                            match proportion_tp_sell(&p) {
                                Some((_, amount)) => amount,
                                None => continue,
                            }
                        } else {
                            rem
                        };
                        let mut marked: Option<(QuoteCall, alloy::primitives::U256)> = None;
                        for qc in quote_calls(&p, quote_amt, venue_of(p.venue, &venues), &ctx) {
                            let body = eth_call_rpc_body(
                                eoa,
                                qc.call.to,
                                qc.call.value,
                                &qc.call.calldata,
                            );
                            let got = rpc
                                .eth_call_text(&body)
                                .and_then(|t| parse_eth_call_bytes(&t))
                                .and_then(|b| proceeds_from_return(qc.path, &b));
                            if let Some(mark) = got {
                                marked = Some((qc, mark));
                                break;
                            }
                        }
                        match marked {
                            None => {
                                if quote_failed.insert(key) {
                                    tape_sidecar_decision(
                                        &exit_tape,
                                        "QuoteFail",
                                        p.our_hash.unwrap_or_default(),
                                        p.our_hash,
                                        Some(p.venue),
                                        Some(p.token),
                                        p.leader,
                                    );
                                }
                            }
                            Some((qc, mark)) => {
                                quote_failed.remove(&key);
                                let mut row = p.clone();
                                match qc.path {
                                    QuotePath::Venue => {}
                                    QuotePath::Resolve => row.venue = VenueId::Patched,
                                    QuotePath::PonsPool => {
                                        // The curve is gone; this row now sells on the
                                        // pool. Persist so first-sell / clock dumps —
                                        // and the next quote — go there too.
                                        if let Some(route) = qc.route.clone() {
                                            row.route = route.clone();
                                            let mut open = exit_open.lock().unwrap();
                                            if let Some(live) =
                                                open.positions.iter_mut().find(|l| {
                                                    l.our_hash == p.our_hash && l.token == p.token
                                                })
                                            {
                                                live.route = route;
                                            }
                                            drop(open);
                                            tape_sidecar_decision(
                                                &exit_tape,
                                                "Graduated",
                                                p.our_hash.unwrap_or_default(),
                                                p.our_hash,
                                                Some(p.venue),
                                                Some(p.token),
                                                p.leader,
                                            );
                                            book_dirty = true;
                                        }
                                    }
                                }
                                let floor_bps = exit_floors
                                    .lock()
                                    .unwrap()
                                    .get(&p.leader)
                                    .copied()
                                    .unwrap_or(0);
                                let fired = if tp {
                                    fire_proportion_tp(
                                        &exit_wallet,
                                        &exit_open,
                                        &exit_tx,
                                        &exit_tape,
                                        &venues,
                                        &row,
                                        mark,
                                        floor_bps,
                                    )
                                } else {
                                    fire_lane_a_dump(
                                        &exit_wallet,
                                        &exit_open,
                                        &exit_tx,
                                        &exit_tape,
                                        &venues,
                                        &row,
                                        mark,
                                        floor_bps,
                                    )
                                };
                                if fired {
                                    quote_clock.hold(key, now, Duration::from_secs(1));
                                }
                            }
                        }
                    }
                }
                if book_dirty {
                    if let Some(path) = &exit_book {
                        let nonce = exit_wallet
                            .lock()
                            .ok()
                            .and_then(|g| g.as_ref().map(|(pool, _)| pool.nonce(0)))
                            .unwrap_or(0);
                        persist_book(path, nonce, exit_open.as_ref(), exit_inv.as_ref());
                    }
                }
                let wait = heap
                    .peek_deadline()
                    .map(|d| d.saturating_duration_since(Instant::now()))
                    .unwrap_or(Duration::from_millis(100))
                    .min(Duration::from_millis(100));
                let wait = if wait.is_zero() {
                    Duration::from_millis(100)
                } else {
                    wait
                };
                // Funding snapshot feeds the fire path (eoa_wei_cached): 15 s.
                // The 50-bag ghost/catch-up sweep and slow inventory read are
                // bookkeeping: 60 s. A fill (funding_dirty) still triggers both.
                let funding_due =
                    funding_dirty || last_funding.elapsed() >= Duration::from_secs(15);
                let sweep_due = funding_dirty || last_sweep.elapsed() >= Duration::from_secs(60);
                if funding_due || sweep_due {
                    let pair = exit_wallet.lock().ok().and_then(|g| {
                        g.as_ref().and_then(|(pool, _)| {
                            pool.pair(0)
                                .map(|(eoa, swapper)| (eoa, swapper, pool.executes_as_eoa(0)))
                        })
                    });
                    if let Some((eoa, swapper, on_eoa)) = pair {
                        if funding_due {
                            if let Some(snap) = rpc.snapshot_funding(eoa, swapper, on_eoa) {
                                if let Some(path) = &exit_balances {
                                    let _ = write_funding_snapshot(path, &snap);
                                }
                            }
                        }
                        if sweep_due {
                            let bags = exit_open.lock().unwrap().positions.clone();
                            for pos in bags {
                                let remaining = pos.amount.saturating_sub(pos.sold);
                                if !pos.fill_known
                                    || remaining.is_zero()
                                    || pos.pending_exit.is_some()
                                    || !pos.pending_fills.is_empty()
                                    || is_funding_asset(pos.token)
                                {
                                    continue;
                                }
                                let reserved = exit_wallet
                                    .lock()
                                    .ok()
                                    .and_then(|g| {
                                        g.as_ref().map(|(pool, _)| pool.reserved(pos.wallet_index))
                                    })
                                    .unwrap_or(false);
                                if reserved {
                                    continue;
                                }
                                // A balance is evidence only at a height that includes
                                // every receipt applied to this row. A replica behind
                                // the pin answers with an error: no read, no decision.
                                let Some(pin) =
                                    sweep_pin(pos.settled_block, exit_heads.snapshot().0)
                                else {
                                    continue;
                                };
                                let Some(bal) = rpc.balance_of_at(pos.token, eoa, pin) else {
                                    continue;
                                };
                                let reserved = exit_wallet
                                    .lock()
                                    .ok()
                                    .and_then(|g| {
                                        g.as_ref().map(|(pool, _)| pool.reserved(pos.wallet_index))
                                    })
                                    .unwrap_or(false);
                                let mut decision: Option<&'static str> = None;
                                let mut compact_dirty = false;
                                {
                                    let mut open = exit_open.lock().unwrap();
                                    if let Some(live) = open.matching_mut(pos.leader, pos.token) {
                                        compact_dirty = compact_outstanding(live);
                                    }
                                    let ghost = open
                                        .matching(pos.leader, pos.token)
                                        .is_some_and(|live| is_ghost_row(live, bal, reserved));
                                    if !ghost {
                                        confirm_ghost(
                                            &mut ghost_seen,
                                            (pos.leader, pos.token),
                                            false,
                                        );
                                    }
                                    if ghost {
                                        // A drop is irreversible; the zero must hold on
                                        // consecutive sweeps before the row goes.
                                        if confirm_ghost(
                                            &mut ghost_seen,
                                            (pos.leader, pos.token),
                                            true,
                                        ) && open.drop_matching(pos.leader, pos.token)
                                        {
                                            decision = Some("GhostDrop");
                                        }
                                    } else if let Some(live) =
                                        open.matching_mut(pos.leader, pos.token)
                                    {
                                        if let Some(delta) = catch_up_delta(live, bal, reserved) {
                                            apply_cmd(
                                                live,
                                                &mut inventory,
                                                EngineCmd::AddFill { amount: delta },
                                            );
                                            decision = Some("CatchUp");
                                        } else if let Some(have) =
                                            catch_down_delta(live, bal, reserved)
                                        {
                                            apply_cmd(
                                                live,
                                                &mut inventory,
                                                EngineCmd::CatchDown { have },
                                            );
                                            decision = Some("CatchDown");
                                        }
                                    }
                                }
                                if let Some(decision) = decision {
                                    tape_sidecar_decision(
                                        &exit_tape,
                                        decision,
                                        pos.our_hash.unwrap_or_default(),
                                        pos.our_hash,
                                        Some(pos.venue),
                                        Some(pos.token),
                                        pos.leader,
                                    );
                                }
                                if decision.is_some() || compact_dirty {
                                    if let Some(path) = &exit_book {
                                        let nonce = exit_wallet
                                            .lock()
                                            .ok()
                                            .and_then(|g| {
                                                g.as_ref()
                                                    .map(|(pool, _)| pool.nonce(pos.wallet_index))
                                            })
                                            .unwrap_or(0);
                                        persist_book(
                                            path,
                                            nonce,
                                            exit_open.as_ref(),
                                            exit_inv.as_ref(),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    if funding_due {
                        last_funding = Instant::now();
                    }
                    if sweep_due {
                        last_sweep = Instant::now();
                    }
                }
                let bags = exit_open.lock().unwrap().positions.clone();
                for pos in bags {
                    if is_funding_asset(pos.token) {
                        continue;
                    }
                    let key = (pos.leader, pos.token);
                    let (unresolved, received) = {
                        let inv = exit_inv.lock().unwrap();
                        inv.get(pos.leader, pos.token)
                            .map(|i| (!i.receipt_resolved || i.needs_raise, i.received))
                            .unwrap_or((true, alloy::primitives::U256::ZERO))
                    };
                    let need_fast = if unresolved {
                        let now = Instant::now();
                        let win = fast_window_since(fast_since.get(&key).copied(), received, now);
                        fast_since.insert(key, win);
                        fast_inventory_open(win.1, now)
                    } else {
                        fast_since.remove(&key);
                        false
                    };
                    if !need_fast && !sweep_due {
                        continue;
                    }
                    let Some(chain) = rpc.balance_of(pos.token, pos.leader) else {
                        continue;
                    };
                    let raised = {
                        let mut inv = exit_inv.lock().unwrap();
                        if let Some(received) =
                            raise_received(inv.get(pos.leader, pos.token), chain)
                        {
                            apply_cmd(
                                &mut pos.clone(),
                                &mut *inv,
                                EngineCmd::CorrectReceived {
                                    leader: pos.leader,
                                    token: pos.token,
                                    received,
                                },
                            );
                            true
                        } else {
                            false
                        }
                    };
                    if raised {
                        tape_sidecar_decision(
                            &exit_tape,
                            "InvRaise",
                            pos.our_hash.unwrap_or_default(),
                            pos.our_hash,
                            Some(pos.venue),
                            Some(pos.token),
                            pos.leader,
                        );
                        if let Some(path) = &exit_book {
                            let nonce = exit_wallet
                                .lock()
                                .ok()
                                .and_then(|g| {
                                    g.as_ref().map(|(pool, _)| pool.nonce(pos.wallet_index))
                                })
                                .unwrap_or(0);
                            persist_book(path, nonce, exit_open.as_ref(), exit_inv.as_ref());
                        }
                    }
                }
                std::thread::sleep(wait.max(Duration::from_millis(10)));
            }
        });
        while let Some(batch) = drain(&rx) {
            if let Some(paused) = control.get() {
                state.paused = paused;
            }
            if let Some(patched) = control.get_patched() {
                state.patched_copy = patched;
            }
            while let Ok(fresh) = roster_rx.try_recv() {
                roster.reload_cfgs(fresh);
                roster.apply_burns(&worker_burns.lock().unwrap());
                *floors.lock().unwrap() = roster.floors();
                stamp_proportion_tps(&open, &roster);
            }
            let picked = Instant::now();
            let newest = batch.last().expect("drain returns at least one message");
            let (arrival, parsed_at, ordinal, gap_ns) = (
                newest.arrival,
                newest.parsed_at,
                newest.ordinal,
                newest.gap_ns,
            );
            msgs += batch.len() as u64;
            let parse_ns = parsed_at.duration_since(arrival).as_nanos() as u64;
            let queue_ns = picked.duration_since(parsed_at).as_nanos() as u64;
            let mut frames: Vec<FeedFrame> = batch.into_iter().flat_map(|m| m.frames).collect();
            frames.sort_by_key(|f| f.sequence);
            // Two sources, one block number: whoever delivered it first decided it.
            let before = frames.len();
            frames.retain(|f| dedupe.admit(f.sequence));
            duplicates += (before - frames.len()) as u64;
            if let Some(f) = frames.last() {
                last_seq = f.sequence;
            }
            let age = picked.duration_since(arrival);
            let keep = keep_newest(frames.len(), age, max_frames, max_age);
            if keep == 0 && !frames.is_empty() {
                skipped_stale += 1;
                io.tape(TapeRow::skip_stale(
                    frames.last().map(|f| f.sequence),
                    queue_ns,
                ));
            }
            let split = split_newest(&frames, keep);
            let t0 = Instant::now();
            let arm = !state.shadow && dual.is_some() && nonce_ready;
            // Wake the send thread now so its ~100 µs park exit overlaps detect and the
            // hand-off below finds it spinning (send_wait_ns ≈ µs).
            if should_arm(arm, frames.len(), spin_window) {
                hand_off_arm(&send_tx, &arm_in_flight);
            }
            let mut batch_all = Vec::new();
            let mut payload_count = 0usize;
            let mut seq = 0u64;
            let now_unix = unix_now_secs();
            let mut last_lag = mirror::hot_path::ChainLag::default();
            let mut detect_ns = 0u64;
            // Recovery pre-pass. Backlog: router-bound only. Live: claimed first;
            // leftover ECDSA runs after hand_off.
            let mut router_bound = 0usize;
            let mut work: Vec<(&FeedFrame, Vec<mirror::recover::RecoveredTx>)> = Vec::new();
            let mut leftovers: Vec<(&FeedFrame, Vec<mirror::recover::RecoveredTx>, Vec<Vec<u8>>)> =
                Vec::new();
            {
                let claims = |to: Address, sel: [u8; 4]| classify(to, sel, &idx, &venues).is_some();
                let claimed_rec = |t: &mirror::recover::RecoveredTx| {
                    t.to.is_some_and(|to| {
                        let mut sel = [0u8; 4];
                        if t.input.len() >= 4 {
                            sel.copy_from_slice(&t.input[..4]);
                        }
                        claims(to, sel)
                    })
                };
                for f in split.backlog {
                    // RPC blocks arrive recovered: filter, no ECDSA. Feed frames: peek then recover.
                    let rec = match &f.recovered {
                        Some(r) => r
                            .iter()
                            .filter(|t| {
                                t.to.is_some_and(|to| {
                                    let mut sel = [0u8; 4];
                                    if t.input.len() >= 4 {
                                        sel.copy_from_slice(&t.input[..4]);
                                    }
                                    claims(to, sel)
                                })
                            })
                            .cloned()
                            .collect(),
                        None => recover_router_bound(&f.payloads, &claims),
                    };
                    if rec.is_empty() {
                        continue;
                    }
                    router_bound += rec.len();
                    work.push((f, rec));
                }
                for f in split.live {
                    payload_count += f.tx_count();
                    match &f.recovered {
                        Some(r) => {
                            let mut claimed = Vec::new();
                            let mut leftover = Vec::new();
                            for t in r {
                                if claimed_rec(t) {
                                    claimed.push(t.clone());
                                } else {
                                    leftover.push(t.clone());
                                }
                            }
                            if !leftover.is_empty() {
                                leftovers.push((f, leftover, Vec::new()));
                            }
                            if !claimed.is_empty() {
                                work.push((f, claimed));
                            }
                        }
                        None => {
                            let (claimed_raws, leftover_raws) = split_claimed(&f.payloads, &claims);
                            if !leftover_raws.is_empty() {
                                leftovers.push((
                                    f,
                                    Vec::new(),
                                    leftover_raws.iter().map(|s| s.to_vec()).collect(),
                                ));
                            }
                            // Claimed ECDSA in parallel (block order kept): a busy
                            // block N no longer pays one serial recovery per
                            // router-bound tx before the fire.
                            let rec = recover_claimed(&claimed_raws);
                            if !rec.is_empty() {
                                work.push((f, rec));
                            }
                        }
                    }
                }
            }
            // Measurement, not a gate: a token traded in a later frame of this batch.
            let per_frame: Vec<HashSet<Address>> = work
                .iter()
                .map(|(_, rec)| tokens_traded(rec, &idx, &venues))
                .collect();
            let contested = contested_after(&per_frame);
            let (exec_head, seq_head) = heads.snapshot();
            let head_now = if seq_head > 0 { seq_head } else { exec_head };
            let unseen = unseen_blocks(head_now, last_seq);
            for (i, (f, recovered)) in work.iter().enumerate() {
                seq = f.sequence;
                last_lag = chain_lag(f.timestamp, now_unix, f.sequence, head_now);
                let mut wallet_g = wallet.lock().unwrap();
                let mut open_g = open.lock().unwrap();
                let mut inv_g = inventory.lock().unwrap();
                let mut packed_pending = Vec::new();
                let fire = wallet_g.as_mut().map(|(pool, signers)| FireHook {
                    pool,
                    signers,
                    arm,
                    contested: Some(&contested[i]),
                    packed_out: Some(&mut packed_pending),
                });
                let mut exit_ctx = ExitCtx {
                    open: &mut *open_g,
                    inventory: &mut *inv_g,
                    queued: &mut queued,
                };
                note_ff49_arm_frame(&mut idx, &dual, f.sequence, recovered);
                let mut batch = detect_txs(
                    recovered,
                    false,
                    &mut roster,
                    &mut state,
                    &mut idx,
                    &venues,
                    fire,
                    Some(&mut exit_ctx),
                    Some(f.sequence),
                );
                for row in &mut batch {
                    row.source = Some(f.source.as_str());
                    row.arrival_unix_ns = f.arrival_unix_ns;
                    row.t_first_byte_ns = f.first_byte_unix_ns;
                    row.t_frame_done_ns = f.arrival_unix_ns;
                    row.reader = f.reader;
                    row.socket_id = f.socket_id;
                }
                if arm {
                    for burst in packed_pending {
                        let Some(row) = batch.iter().find(|r| {
                            r.claim_index == Some(burst.claim.index)
                                && r.exit.as_deref() == Some("Packed")
                        }) else {
                            continue;
                        };
                        let (sell_tx, sell_rx) = std::sync::mpsc::sync_channel(1);
                        let buy_hash = signed_hash(&burst.buy);
                        let hold_sell = open_g.positions.iter().any(|p| {
                            p.our_hash == buy_hash && p.sell_after_blocks.unwrap_or(0) >= 1
                        });
                        let handed = hand_off_packed(
                            &send_tx,
                            burst.claim.index,
                            burst.buy.clone(),
                            buy_hash,
                            sell_rx,
                            row.venue,
                            row.token,
                            row.leader,
                            hold_sell,
                        );
                        if handed {
                            if detect_ns == 0 {
                                detect_ns = t0.elapsed().as_nanos() as u64;
                            }
                            let sell = wallet_g
                                .as_ref()
                                .and_then(|(_, signers)| sign_packed_sell(&burst, signers))
                                .unwrap_or_default();
                            if hold_sell {
                                if let Some(p) =
                                    open_g.positions.iter_mut().find(|p| p.our_hash == buy_hash)
                                {
                                    p.delayed_sell = Some(sell.clone());
                                    if let Some(h) = signed_hash(&sell) {
                                        p.pending_exit = Some(h);
                                        p.pending_exit_close = true;
                                    }
                                }
                                let _ = sell_tx.send(Vec::new());
                            } else {
                                let _ = sell_tx.send(sell);
                            }
                        } else if let Some((pool, _)) = wallet_g.as_mut() {
                            pool.rollback_pair(burst.claim.index);
                            open_g.drop_in_flight(burst.claim.index);
                        }
                    }
                    for row in &batch {
                        if row.exit.as_deref() == Some("Packed") {
                            continue;
                        }
                        if let (Some(raw), Some(claim_idx)) =
                            (row.signed.as_deref(), row.claim_index)
                        {
                            let handed = match row.exit.as_deref() {
                                Some("Add") => hand_off_add(
                                    &send_tx,
                                    claim_idx,
                                    raw.to_vec(),
                                    row.our_hash,
                                    row.venue,
                                    row.token,
                                    row.leader,
                                ),
                                Some(exit) if exit != "Ignore" => {
                                    let entry = row.token.and_then(|t| {
                                        open_g.matching(row.leader, t).and_then(|p| p.our_hash)
                                    });
                                    hand_off_exit(
                                        &send_tx,
                                        claim_idx,
                                        raw.to_vec(),
                                        row.our_hash,
                                        row.venue,
                                        row.token,
                                        row.leader,
                                        entry,
                                        exit == "Dump",
                                        alloy::primitives::U256::ZERO,
                                    )
                                }
                                _ => {
                                    let handed = hand_off_send(
                                        &send_tx,
                                        claim_idx,
                                        raw.to_vec(),
                                        row.our_hash,
                                        row.venue,
                                        row.token,
                                        row.leader,
                                        None,
                                    );
                                    if handed {
                                        if let Some(token) = row.token {
                                            if !token.is_zero()
                                                && roster
                                                    .get(row.leader)
                                                    .is_some_and(|c| !c.reentries)
                                            {
                                                let _ = burns_tx.try_send((row.leader, token));
                                            }
                                        }
                                    }
                                    handed
                                }
                            };
                            if !handed {
                                if let Some((pool, _)) = wallet_g.as_mut() {
                                    if row.exit.as_deref() == Some("Packed") {
                                        pool.rollback_pair(claim_idx);
                                    } else {
                                        pool.rollback(claim_idx);
                                    }
                                }
                                match row.exit.as_deref() {
                                    Some("Add") => {
                                        if let (Some(h), Some(token)) = (row.our_hash, row.token) {
                                            open_g.clear_pending_fill(row.leader, token, h);
                                        }
                                    }
                                    Some("Dump") => {
                                        if let (Some(leader), Some(token)) =
                                            (Some(row.leader), row.token)
                                        {
                                            if let Some(pos) = open_g.matching_mut(leader, token) {
                                                if let Some(f) = pos.pending.take() {
                                                    pos.sold = pos.sold.saturating_sub(f.num);
                                                }
                                                pos.claimed = false;
                                            }
                                        }
                                    }
                                    _ => {
                                        open_g.drop_in_flight(claim_idx);
                                    }
                                }
                            } else if detect_ns == 0 {
                                detect_ns = t0.elapsed().as_nanos() as u64;
                            }
                        }
                    }
                }
                observe_frame_curves(recovered, &idx, &mut curves);
                let mut lane_a_dumps: Vec<(Position, alloy::primitives::U256)> = Vec::new();
                let mut prop_dumps: Vec<(Position, alloy::primitives::U256)> = Vec::new();
                let mut delayed_posts: Vec<(Position, &'static str)> = Vec::new();
                for p in open_g.positions.iter_mut() {
                    // Same-block CPMM mark, any venue. No local state (pool token,
                    // pre-boot launch, stale reserves) is not a disarm: the exit
                    // sidecar quotes our own sell calldata for those rows.
                    if quote_gate(p) {
                        let rem = p.amount.saturating_sub(p.sold);
                        if let Some(mark) = curves.mark_sell(p.token, rem) {
                            if lane_a_should_dump(p, mark) {
                                lane_a_dumps.push((p.clone(), mark));
                            }
                        }
                    } else if proportion_tp_gate(p) {
                        if let Some((_, amount)) = proportion_tp_sell(p) {
                            if let Some(mark) = curves.mark_sell(p.token, amount) {
                                if proportion_tp_hit(p, amount, mark) {
                                    prop_dumps.push((p.clone(), mark));
                                }
                            }
                        }
                    }
                    if let Some(reason) = delayed_packed_reason(p, f.sequence) {
                        delayed_posts.push((p.clone(), reason));
                    }
                }
                drop(open_g);
                drop(inv_g);
                drop(wallet_g);
                if arm {
                    for (p, mark) in lane_a_dumps {
                        let floor_bps = roster.get(p.leader).map(|c| c.exit_floor_bps).unwrap_or(0);
                        fire_lane_a_dump(
                            &wallet, &open, &send_tx, &io, &venues, &p, mark, floor_bps,
                        );
                    }
                    for (p, mark) in prop_dumps {
                        let floor_bps = roster.get(p.leader).map(|c| c.exit_floor_bps).unwrap_or(0);
                        fire_proportion_tp(
                            &wallet, &open, &send_tx, &io, &venues, &p, mark, floor_bps,
                        );
                    }
                    for (p, reason) in delayed_posts {
                        post_delayed_packed_sell(&p, reason, &open, &send_tx, &io);
                    }
                }
                batch_all.extend(batch);
            }
            if detect_ns == 0 {
                detect_ns = t0.elapsed().as_nanos() as u64;
            }
            for (f, ready, raw) in leftovers {
                let recovered = if !raw.is_empty() {
                    recover_parallel(&raw)
                } else {
                    ready
                };
                if recovered.is_empty() {
                    continue;
                }
                seq = f.sequence;
                last_lag = chain_lag(f.timestamp, now_unix, f.sequence, head_now);
                let mut wallet_g = wallet.lock().unwrap();
                let mut open_g = open.lock().unwrap();
                let mut inv_g = inventory.lock().unwrap();
                let mut packed_pending = Vec::new();
                let fire = wallet_g.as_mut().map(|(pool, signers)| FireHook {
                    pool,
                    signers,
                    arm,
                    contested: None,
                    packed_out: Some(&mut packed_pending),
                });
                let mut exit_ctx = ExitCtx {
                    open: &mut *open_g,
                    inventory: &mut *inv_g,
                    queued: &mut queued,
                };
                note_ff49_arm_frame(&mut idx, &dual, f.sequence, &recovered);
                let mut batch = detect_txs(
                    &recovered,
                    false,
                    &mut roster,
                    &mut state,
                    &mut idx,
                    &venues,
                    fire,
                    Some(&mut exit_ctx),
                    Some(f.sequence),
                );
                for row in &mut batch {
                    row.source = Some(f.source.as_str());
                    row.arrival_unix_ns = f.arrival_unix_ns;
                    row.t_first_byte_ns = f.first_byte_unix_ns;
                    row.t_frame_done_ns = f.arrival_unix_ns;
                    row.reader = f.reader;
                    row.socket_id = f.socket_id;
                }
                if arm {
                    for burst in packed_pending {
                        let Some(row) = batch.iter().find(|r| {
                            r.claim_index == Some(burst.claim.index)
                                && r.exit.as_deref() == Some("Packed")
                        }) else {
                            continue;
                        };
                        let (sell_tx, sell_rx) = std::sync::mpsc::sync_channel(1);
                        let buy_hash = signed_hash(&burst.buy);
                        let hold_sell = open_g.positions.iter().any(|p| {
                            p.our_hash == buy_hash && p.sell_after_blocks.unwrap_or(0) >= 1
                        });
                        let handed = hand_off_packed(
                            &send_tx,
                            burst.claim.index,
                            burst.buy.clone(),
                            buy_hash,
                            sell_rx,
                            row.venue,
                            row.token,
                            row.leader,
                            hold_sell,
                        );
                        if handed {
                            let sell = wallet_g
                                .as_ref()
                                .and_then(|(_, signers)| sign_packed_sell(&burst, signers))
                                .unwrap_or_default();
                            if hold_sell {
                                if let Some(p) =
                                    open_g.positions.iter_mut().find(|p| p.our_hash == buy_hash)
                                {
                                    p.delayed_sell = Some(sell.clone());
                                    if let Some(h) = signed_hash(&sell) {
                                        p.pending_exit = Some(h);
                                        p.pending_exit_close = true;
                                    }
                                }
                                let _ = sell_tx.send(Vec::new());
                            } else {
                                let _ = sell_tx.send(sell);
                            }
                        } else if let Some((pool, _)) = wallet_g.as_mut() {
                            pool.rollback_pair(burst.claim.index);
                            open_g.drop_in_flight(burst.claim.index);
                        }
                    }
                    for row in &batch {
                        if row.exit.as_deref() == Some("Packed") {
                            continue;
                        }
                        if let (Some(raw), Some(claim_idx)) =
                            (row.signed.as_deref(), row.claim_index)
                        {
                            let handed = match row.exit.as_deref() {
                                Some("Add") => hand_off_add(
                                    &send_tx,
                                    claim_idx,
                                    raw.to_vec(),
                                    row.our_hash,
                                    row.venue,
                                    row.token,
                                    row.leader,
                                ),
                                Some(exit) if exit != "Ignore" => {
                                    let entry = row.token.and_then(|t| {
                                        open_g.matching(row.leader, t).and_then(|p| p.our_hash)
                                    });
                                    hand_off_exit(
                                        &send_tx,
                                        claim_idx,
                                        raw.to_vec(),
                                        row.our_hash,
                                        row.venue,
                                        row.token,
                                        row.leader,
                                        entry,
                                        exit == "Dump",
                                        alloy::primitives::U256::ZERO,
                                    )
                                }
                                _ => {
                                    let handed = hand_off_send(
                                        &send_tx,
                                        claim_idx,
                                        raw.to_vec(),
                                        row.our_hash,
                                        row.venue,
                                        row.token,
                                        row.leader,
                                        None,
                                    );
                                    if handed {
                                        if let Some(token) = row.token {
                                            if !token.is_zero()
                                                && roster
                                                    .get(row.leader)
                                                    .is_some_and(|c| !c.reentries)
                                            {
                                                let _ = burns_tx.try_send((row.leader, token));
                                            }
                                        }
                                    }
                                    handed
                                }
                            };
                            if !handed {
                                if let Some((pool, _)) = wallet_g.as_mut() {
                                    if row.exit.as_deref() == Some("Packed") {
                                        pool.rollback_pair(claim_idx);
                                    } else {
                                        pool.rollback(claim_idx);
                                    }
                                }
                                match row.exit.as_deref() {
                                    Some("Add") => {
                                        if let (Some(h), Some(token)) = (row.our_hash, row.token) {
                                            open_g.clear_pending_fill(row.leader, token, h);
                                        }
                                    }
                                    Some("Dump") => {
                                        if let (Some(leader), Some(token)) =
                                            (Some(row.leader), row.token)
                                        {
                                            if let Some(pos) = open_g.matching_mut(leader, token) {
                                                if let Some(f) = pos.pending.take() {
                                                    pos.sold = pos.sold.saturating_sub(f.num);
                                                }
                                                pos.claimed = false;
                                            }
                                        }
                                    }
                                    _ => {
                                        open_g.drop_in_flight(claim_idx);
                                    }
                                }
                            }
                        }
                    }
                }
                observe_frame_curves(&recovered, &idx, &mut curves);
                let mut lane_a_dumps: Vec<(Position, alloy::primitives::U256)> = Vec::new();
                let mut prop_dumps: Vec<(Position, alloy::primitives::U256)> = Vec::new();
                let mut delayed_posts: Vec<(Position, &'static str)> = Vec::new();
                for p in open_g.positions.iter_mut() {
                    if quote_gate(p) {
                        let rem = p.amount.saturating_sub(p.sold);
                        if let Some(mark) = curves.mark_sell(p.token, rem) {
                            if lane_a_should_dump(p, mark) {
                                lane_a_dumps.push((p.clone(), mark));
                            }
                        }
                    } else if proportion_tp_gate(p) {
                        if let Some((_, amount)) = proportion_tp_sell(p) {
                            if let Some(mark) = curves.mark_sell(p.token, amount) {
                                if proportion_tp_hit(p, amount, mark) {
                                    prop_dumps.push((p.clone(), mark));
                                }
                            }
                        }
                    }
                    if let Some(reason) = delayed_packed_reason(p, f.sequence) {
                        delayed_posts.push((p.clone(), reason));
                    }
                }
                drop(open_g);
                drop(inv_g);
                drop(wallet_g);
                if arm {
                    for (p, mark) in lane_a_dumps {
                        let floor_bps = roster.get(p.leader).map(|c| c.exit_floor_bps).unwrap_or(0);
                        fire_lane_a_dump(
                            &wallet, &open, &send_tx, &io, &venues, &p, mark, floor_bps,
                        );
                    }
                    for (p, mark) in prop_dumps {
                        let floor_bps = roster.get(p.leader).map(|c| c.exit_floor_bps).unwrap_or(0);
                        fire_proportion_tp(
                            &wallet, &open, &send_tx, &io, &venues, &p, mark, floor_bps,
                        );
                    }
                    for (p, reason) in delayed_posts {
                        post_delayed_packed_sell(&p, reason, &open, &send_tx, &io);
                    }
                }
                batch_all.extend(batch);
            }
            if !split.backlog.is_empty() {
                coalesced += 1;
                frames_dropped += split.backlog.len() as u64;
                io.tape(TapeRow::coalesced(
                    split.live.last().map(|f| f.sequence),
                    split.backlog.first().map(|f| f.sequence),
                    split.backlog.last().map(|f| f.sequence),
                    split.backlog.len() as u64,
                    router_bound,
                ));
            }
            let detect_ns = detect_ns;
            let (exec_head, seq_head) = heads.snapshot();
            let chain_head = if seq_head > 0 { seq_head } else { exec_head };
            for row in &mut batch_all {
                if row.decision == "WouldFire" {
                    row.queue_ns = Some(queue_ns);
                    row.detect_ns = Some(detect_ns);
                    if exec_head > 0 {
                        row.exec_head = Some(exec_head);
                    }
                    if chain_head > 0 {
                        row.chain_head = Some(chain_head);
                    }
                    if let (Some(head), Some(leader)) = (row.chain_head, row.leader_seq) {
                        row.feed_lag = Some(head as i64 - leader as i64);
                    }
                    row.wall_lag_secs = last_lag.wall_secs;
                    row.unseen_blocks = unseen;
                }
            }
            if state.take_dirty() {
                io.state(&state);
            }
            let hot: Vec<TapeRow> = batch_all
                .iter()
                .filter(|r| tape_hot_path(r))
                .cloned()
                .collect();
            if let Some(path) = &fills_path {
                for r in &hot {
                    if r.decision != "OurFill" {
                        continue;
                    }
                    let (Some(token), Some(our_hash)) = (r.token, r.our_hash) else {
                        continue;
                    };
                    mirror::fills::try_append_our_fill(
                        path,
                        &mirror::fills::FillLine {
                            ts: unix_now_secs(),
                            token,
                            leader: r.leader,
                            our_hash,
                            entry_delta: r.entry_delta,
                            tx_hash: Some(r.tx_hash)
                                .filter(|h| *h != alloy::primitives::B256::ZERO),
                        },
                    );
                }
            }
            io.tape_all(hot);
            if keep_census {
                recs.push(LiveRec {
                    ordinal,
                    seq,
                    frames: split.live.len(),
                    payloads: payload_count,
                    gap_ns,
                    parse_ns,
                    queue_ns,
                    detect_ns,
                    total_ns: arrival.elapsed().as_nanos() as u64,
                });
                rows.extend(batch_all);
            }
        }
        stop.store(true, Ordering::Relaxed);
        let _ = exit_thread.join();
        drop(send_tx);
        let _ = send_thread.join();
        let _ = watcher.join();
        drop(roster_rx);
        drop(io);
        if let Some(h) = io_thread {
            let _ = h.join();
        }
        WorkerOut {
            recs,
            rows,
            last_seq,
            skipped_stale,
            coalesced,
            frames_dropped,
            duplicates,
            msgs,
            state,
        }
    });
    let reader_stop = Arc::new(AtomicBool::new(false));
    let reader_shut = Arc::new(Mutex::new(None::<feed_reader::Shutdown>));
    let mut handle = if let Some(url) = direct_url {
        match feed_reader::kind_from_env() {
            feed_reader::FeedReaderKind::Tokio => {
                tokio::spawn(read_direct_forever(url, tx, Arc::clone(&feed_hi)))
            }
            feed_reader::FeedReaderKind::Blocking => {
                let token = direct_token.expect("token");
                let target = feed_reader::target_from_token(&token, tier)
                    .map_err(|_| anyhow!("invalid direct feed token"))?;
                read_blocking(
                    target,
                    tx,
                    Arc::clone(&feed_hi),
                    Arc::clone(&reader_stop),
                    Arc::clone(&reader_shut),
                )
            }
        }
    } else {
        tokio::spawn(read_feed(feed, tx, Arc::clone(&feed_hi), FrameSource::Feed))
    };
    let reader_err = if seconds == 0 {
        match (&mut handle).await {
            Ok(Err(e)) => Some(e),
            Ok(Ok(())) => Some(anyhow!("feed closed")),
            Err(_) => Some(anyhow!("feed reader failed")),
        }
    } else {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(seconds)) => {
                reader_stop.store(true, Ordering::Relaxed);
                if let Ok(mut g) = reader_shut.lock() {
                    if let Some(s) = g.take() {
                        s.shutdown();
                    }
                }
                handle.abort();
                let _ = (&mut handle).await;
                None
            }
            res = &mut handle => Some(match res {
                Ok(Err(e)) => e,
                Ok(Ok(())) => anyhow!("feed closed"),
                Err(_) => anyhow!("feed reader failed"),
            }),
        }
    };
    // The race thread holds a mailbox sender; stop it so the worker sees disconnect.
    race_stop.store(true, Ordering::Relaxed);
    if let Some(h) = race_thread {
        let _ = h.join();
    }
    if let Some(err) = reader_err {
        return Err(err);
    }
    let joined = worker.join();
    if let Some(mut state) = match &joined {
        Ok(out) => state_to_persist(Ok::<_, ()>(out.state.clone())),
        Err(_) => state_to_persist::<()>(Err(())),
    } {
        if let Some(path) = &state_path {
            state.save(path)?;
        }
    }
    let out = joined.map_err(|_| anyhow!("detect worker panicked"))?;
    let dropped = out.frames_dropped;
    println!(
        "live policy max_frames={max_frames} max_age_ms={} coalesced={} frames_dropped={} skipped_stale={} duplicates={}",
        max_age.as_millis(),
        out.coalesced,
        out.frames_dropped,
        out.skipped_stale,
        out.duplicates
    );
    print!("{}", format_census(&summarize(&out.rows)));
    if tape_path.is_none() {
        flush_tape(&out.rows, None)?;
    }
    if out.recs.is_empty() {
        println!(
            "live msgs={} frames_dropped={dropped} last_seq={} skipped_stale={}{}",
            out.msgs,
            out.last_seq,
            out.skipped_stale,
            if out.msgs == 0 {
                " (no frames processed; relay up?)"
            } else {
                " (samples not retained)"
            }
        );
        if strict {
            anyhow::bail!("live produced no samples");
        }
        return Ok(());
    }
    let steady_p99 = report_live(&out.recs, dropped, out.last_seq, skip);
    if strict {
        let p99 =
            steady_p99.ok_or_else(|| anyhow!("live --strict needs more samples than --skip"))?;
        if !gate_ok(p99) {
            anyhow::bail!("steady p99 exceeded 25ms in-process gate");
        }
    }
    Ok(())
}

fn report_live(recs: &[LiveRec], dropped: u64, last_seq: u64, skip: usize) -> Option<u64> {
    let stage = |pick: &dyn Fn(&LiveRec) -> u64, label: &str, rows: &[LiveRec]| {
        let v: Vec<u64> = rows.iter().map(pick).collect();
        println!(
            "live {label} p50_us={} p99_us={} max_us={}",
            percentile_ns(&v, 50.0) / 1000,
            percentile_ns(&v, 99.0) / 1000,
            v.iter().copied().max().unwrap_or(0) / 1000
        );
    };

    let max_payloads = recs.iter().map(|r| r.payloads).max().unwrap_or(0);
    let total_payloads: usize = recs.iter().map(|r| r.payloads).sum();
    println!(
        "live msgs={} frames_dropped={dropped} last_seq={last_seq} max_payloads={max_payloads} total_payloads={total_payloads}",
        recs.len()
    );
    stage(&|r| r.total_ns, "total", recs);
    stage(&|r| r.parse_ns, "parse", recs);
    stage(&|r| r.queue_ns, "queue", recs);
    stage(&|r| r.detect_ns, "detect", recs);
    stage(&|r| r.gap_ns, "gap  ", recs);

    let steady_p99 = if recs.len() > skip {
        let steady = &recs[skip..];
        let detect: Vec<u64> = steady.iter().map(|r| r.detect_ns).collect();
        let p99 = percentile_ns(&detect, 99.0);
        println!(
            "live steady skip={skip} msgs={} p50_us={} p99_us={} max_us={} gate_ok={}",
            steady.len(),
            percentile_ns(&detect, 50.0) / 1000,
            p99 / 1000,
            detect.iter().copied().max().unwrap_or(0) / 1000,
            gate_ok(p99)
        );
        Some(p99)
    } else {
        None
    };

    let mut worst: Vec<&LiveRec> = recs.iter().collect();
    worst.sort_unstable_by_key(|r| std::cmp::Reverse(r.detect_ns));
    for r in worst.iter().take(5) {
        println!(
            "worst ord={} seq={} frames={} payloads={} gap_us={} parse_us={} queue_us={} detect_us={} total_us={}",
            r.ordinal,
            r.seq,
            r.frames,
            r.payloads,
            r.gap_ns / 1000,
            r.parse_ns / 1000,
            r.queue_ns / 1000,
            r.detect_ns / 1000,
            r.total_ns / 1000
        );
    }
    steady_p99
}

fn read_blocking(
    target: feed_reader::FeedTarget,
    tx: std::sync::mpsc::Sender<LiveMsg>,
    feed_hi: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    shut: Arc<Mutex<Option<feed_reader::Shutdown>>>,
) -> tokio::task::JoinHandle<Result<()>> {
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("feed-reader".into())
        .spawn(move || {
            if mirror::affinity::cpu_count() >= 4 {
                mirror::affinity::pin_current_cpu(2);
            }
            let mut ordinal = 0usize;
            let mut prev: Option<Instant> = None;
            let r = feed_reader::run_forever_on(
                target,
                |msg| {
                    let text = match std::str::from_utf8(&msg.payload) {
                        Ok(s) => s,
                        Err(_) => return true,
                    };
                    let gap_ns = prev
                        .map(|p| msg.frame_done.duration_since(p).as_nanos() as u64)
                        .unwrap_or(0);
                    prev = Some(msg.frame_done);
                    let mut frames = parse_feed_frame(text);
                    for f in &mut frames {
                        f.source = FrameSource::Direct;
                        f.arrival_unix_ns = Some(msg.frame_done_unix_ns);
                        f.first_byte_unix_ns = Some(msg.first_byte_unix_ns);
                        f.reader = Some("blocking");
                        f.socket_id = Some(0);
                    }
                    if let Some(hi) = frames.iter().map(|f| f.sequence).max() {
                        feed_hi.fetch_max(hi, Ordering::Relaxed);
                    }
                    let live = LiveMsg {
                        arrival: msg.frame_done,
                        parsed_at: Instant::now(),
                        ordinal,
                        gap_ns,
                        frames,
                        first_byte: msg.first_byte,
                    };
                    ordinal += 1;
                    tx.send(live).is_ok()
                },
                &stop,
                0,
                Some(shut.as_ref()),
            );
            let mapped = r.map_err(|e| {
                if e.to_string().contains("detect worker gone") {
                    anyhow!("detect worker gone")
                } else {
                    anyhow!("direct feed connect failed")
                }
            });
            let _ = done_tx.send(mapped);
        })
        .expect("feed-reader");
    tokio::spawn(async move {
        done_rx
            .await
            .unwrap_or_else(|_| Err(anyhow!("feed reader failed")))
    })
}

async fn read_direct_forever(
    url: String,
    tx: std::sync::mpsc::Sender<LiveMsg>,
    feed_hi: Arc<AtomicU64>,
) -> Result<()> {
    loop {
        match read_feed(
            url.clone(),
            tx.clone(),
            Arc::clone(&feed_hi),
            FrameSource::Direct,
        )
        .await
        {
            Err(e) if e.to_string().contains("detect worker gone") => return Err(e),
            _ => {}
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn read_feed(
    feed: String,
    tx: std::sync::mpsc::Sender<LiveMsg>,
    feed_hi: Arc<AtomicU64>,
    source: FrameSource,
) -> Result<()> {
    let fail = if source == FrameSource::Direct {
        "direct feed connect failed"
    } else {
        "feed connect failed"
    };
    let (ws, _) = connect_async(&feed).await.map_err(|_| anyhow!("{fail}"))?;
    let (mut sink, mut stream) = ws.split();
    let mut ping = tokio::time::interval(Duration::from_secs(20));
    ping.tick().await;
    let mut ordinal = 0usize;
    let mut prev: Option<Instant> = None;
    loop {
        tokio::select! {
            _ = ping.tick() => {
                sink.send(Message::Ping(Vec::new().into())).await.map_err(|_| anyhow!("feed ping failed"))?;
            }
            msg = stream.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let arrival = Instant::now();
                        let arrival_unix_ns = unix_now_ns();
                        let gap_ns = prev
                            .map(|p| arrival.duration_since(p).as_nanos() as u64)
                            .unwrap_or(0);
                        prev = Some(arrival);
                        let mut frames = parse_feed_frame(text.as_ref());
                        for f in &mut frames {
                            f.source = source;
                            f.arrival_unix_ns = Some(arrival_unix_ns);
                            f.first_byte_unix_ns = Some(arrival_unix_ns);
                            f.reader = Some("tokio");
                            f.socket_id = Some(0);
                        }
                        if let Some(hi) = frames.iter().map(|f| f.sequence).max() {
                            feed_hi.fetch_max(hi, Ordering::Relaxed);
                        }
                        let msg = LiveMsg {
                            arrival,
                            parsed_at: Instant::now(),
                            ordinal,
                            gap_ns,
                            frames,
                            first_byte: arrival,
                        };
                        ordinal += 1;
                        if tx.send(msg).is_err() {
                            return Err(anyhow!("detect worker gone"));
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => return Err(anyhow!("feed closed")),
                }
            }
        }
    }
}

fn flush_tape(rows: &[TapeRow], tape_path: Option<&Path>) -> Result<()> {
    match tape_path {
        Some(path) => {
            let file = File::create(path).with_context(|| "tape create failed")?;
            write_tape_jsonl(rows, BufWriter::new(file))?;
        }
        None => {
            let stdout = io::stdout();
            write_tape_jsonl(rows, stdout.lock())?;
        }
    }
    Ok(())
}
