use crate::config::lamports;
use crate::detect::{
    decide_enter, lane_for_pack, should_arm, should_flatten_withdraw, ArmedMint, EnterCtx,
    EnterDecision, FirstBuyEvidence, Lane, PackId, PoolOp, DEFAULT_SIZE_SOL,
};
use crate::exec::SwapExec;
use crate::feed::{allow_entry_buy, Decoded};
use crate::follow::{
    apply_move, expire_pending, promote_pending_to_launcher, FollowEvent, FollowState, HopKnobs,
    LamportMove,
};
use crate::position::decide::{ExitReason, PositionMarks};
use crate::position::manager::flatten_mint;
use crate::runtime::RuntimeState;
use crate::store::{CandidateRow, OpenPosition, Store, DEFAULT_LANE};
use solana_sdk::pubkey::Pubkey;
use std::time::{SystemTime, UNIX_EPOCH};

pub async fn on_decoded(
    decoded: Decoded,
    follow: &mut FollowState,
    knobs: &HopKnobs,
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    fresh: bool,
) -> anyhow::Result<()> {
    match decoded {
        Decoded::Ignore => Ok(()),
        Decoded::Moves(moves) => handle_moves(follow, knobs, store, moves).await,
        Decoded::DbcCreate {
            signer,
            mint,
            curve,
        } => handle_dbc(follow, store, rt, exec, signer, mint, curve).await,
        Decoded::Pool(op) => handle_pool(store, rt, exec, op, fresh).await,
        Decoded::PackFirstBuy {
            pack,
            evidence,
            pool,
        } => handle_pack_first_buy(store, rt, exec, pack, evidence, pool, fresh).await,
        Decoded::PackGrind { .. } => Ok(()),
        Decoded::PackCleanup { mint, .. } => handle_pack_cleanup(store, rt, exec, mint).await,
    }
}

async fn handle_moves(
    follow: &mut FollowState,
    knobs: &HopKnobs,
    store: &Store,
    moves: Vec<LamportMove>,
) -> anyhow::Result<()> {
    let mut dirty = false;
    let now = moves.iter().map(|m| m.now_unix).max().unwrap_or(unix_now());
    for mv in &moves {
        let ev = apply_move(follow, knobs, mv);
        tape_follow(store, &ev).await?;
        if !matches!(ev, FollowEvent::Ignored) {
            dirty = true;
        }
    }
    for ev in expire_pending(follow, knobs, now) {
        tape_follow(store, &ev).await?;
        dirty = true;
    }
    if dirty {
        store.save_follow(follow).await?;
    }
    Ok(())
}

async fn tape_follow(store: &Store, ev: &FollowEvent) -> anyhow::Result<()> {
    match ev {
        FollowEvent::Pending { dest, .. } => {
            store.insert_tape("follow", "pending", Some(dest)).await
        }
        FollowEvent::Unwrap { launcher, .. } => {
            store.insert_tape("follow", "unwrap", Some(launcher)).await
        }
        FollowEvent::PendingTtl { dest } => {
            store.insert_tape("follow", "pending_ttl", Some(dest)).await
        }
        FollowEvent::LoggedPinned { dest, .. } => {
            store
                .insert_tape("follow", "logged_pinned", Some(dest))
                .await
        }
        FollowEvent::PromotePending { .. } | FollowEvent::Ignored => Ok(()),
    }
}

async fn handle_dbc(
    follow: &mut FollowState,
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    signer: Pubkey,
    mint: Pubkey,
    curve: Option<Pubkey>,
) -> anyhow::Result<()> {
    if !should_arm(&signer, follow) {
        return Ok(());
    }
    let ev = promote_pending_to_launcher(follow, signer);
    if matches!(ev, FollowEvent::PromotePending { .. }) {
        store.save_follow(follow).await?;
    }
    store
        .upsert_armed(&ArmedMint {
            mint,
            curve,
            launcher: signer,
            ts_unix: unix_now(),
        })
        .await?;
    rotate_pack_lane(store, rt, exec, Lane::LeftoverEarly, mint).await
}

async fn handle_pack_cleanup(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    mint: Pubkey,
) -> anyhow::Result<()> {
    let holding = store
        .load_open_positions()
        .await?
        .into_iter()
        .any(|p| p.mint == mint);
    if !holding {
        return Ok(());
    }
    store
        .insert_tape("exit", "withdraw_missed", Some(&mint))
        .await?;
    flatten_mint(store, rt, exec, mint, ExitReason::Withdraw).await
}

async fn handle_pool(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    op: PoolOp,
    fresh: bool,
) -> anyhow::Result<()> {
    match op {
        PoolOp::CreatePool { mint, pool } => {
            enter_create_pool(store, rt, exec, mint, pool, fresh).await
        }
        PoolOp::Withdraw { pool } => flatten_withdraw(store, rt, exec, pool).await,
        PoolOp::Other => Ok(()),
    }
}

async fn enter_create_pool(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    mint: Pubkey,
    decoded_pool: Pubkey,
    fresh: bool,
) -> anyhow::Result<()> {
    if !allow_entry_buy(fresh) {
        store.insert_tape("skip", "stale", Some(&mint)).await?;
        return Ok(());
    }
    let ctx = load_enter_ctx(store, rt, mint, Lane::LeftoverEarly).await?;
    if leftover_hop_should_rotate(&ctx) {
        rotate_pack_lane(store, rt, exec, Lane::LeftoverEarly, mint).await?;
    }
    enter_lane(
        store,
        rt,
        exec,
        mint,
        Some(decoded_pool),
        Lane::LeftoverEarly,
        false,
    )
    .await
}

async fn handle_pack_first_buy(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    pack: PackId,
    evidence: FirstBuyEvidence,
    pool: Option<Pubkey>,
    fresh: bool,
) -> anyhow::Result<()> {
    let mint = evidence.mint;
    store
        .insert_tape("signal", "pack_first_buy", Some(&mint))
        .await?;
    if !allow_entry_buy(fresh) {
        store.insert_tape("skip", "stale", Some(&mint)).await?;
        return Ok(());
    }
    let lane = lane_for_pack(pack);
    if !store
        .try_insert_first_buy(pack, &mint, &evidence.signers)
        .await?
    {
        return Ok(());
    }
    rotate_pack_lane(store, rt, exec, lane, mint).await?;
    enter_lane(store, rt, exec, mint, pool, lane, true).await
}

async fn rotate_pack_lane(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    lane: Lane,
    new_mint: Pubkey,
) -> anyhow::Result<()> {
    let opens = store.load_open_positions().await?;
    for pos in opens {
        if pos.mint == new_mint {
            continue;
        }
        if Lane::parse(&pos.lane) == Some(lane) {
            flatten_mint(store, rt, exec, pos.mint, ExitReason::Manual).await?;
        }
    }
    Ok(())
}

fn leftover_hop_should_rotate(c: &EnterCtx) -> bool {
    let mut probe = *c;
    let i = Lane::LeftoverEarly.index();
    if probe.open_by_lane[i] {
        probe.open_by_lane[i] = false;
        probe.open_positions = probe.open_positions.saturating_sub(1);
        probe.committed_sol = (probe.committed_sol - probe.size).max(0.0);
    }
    matches!(
        decide_enter(&probe),
        EnterDecision::Buy | EnterDecision::WouldBuy
    )
}

async fn load_enter_ctx(
    store: &Store,
    rt: &RuntimeState,
    mint: Pubkey,
    lane: Lane,
) -> anyhow::Result<EnterCtx> {
    let snap = rt.snapshot();
    let opens = store.load_open_positions().await?;
    let mut open_by_lane = [false; 3];
    for p in &opens {
        if let Some(open_lane) = Lane::parse(&p.lane) {
            open_by_lane[open_lane.index()] = true;
        }
    }
    let existing_owner = store
        .load_candidates()
        .await?
        .iter()
        .find(|c| c.mint == mint)
        .and_then(|c| Lane::parse(&c.owner_lane));
    Ok(EnterCtx {
        mint_armed: store.load_armed().await?.iter().any(|a| a.mint == mint),
        already_bought: store.is_bought(&mint).await?,
        already_attempted: store.is_attempted(&mint).await?,
        open_positions: opens.len(),
        runtime_armed: snap.armed,
        dry_run: snap.dry_run,
        killed: snap.killed,
        mint,
        lane,
        existing_owner,
        open_by_lane,
        committed_sol: opens
            .iter()
            .map(|p| {
                Lane::parse(&p.lane)
                    .map(|open_lane| snap.size_for_lane(open_lane))
                    .unwrap_or(DEFAULT_SIZE_SOL)
            })
            .sum(),
        size: snap.size_for_lane(lane),
        cap: snap.cap_sol,
    })
}

async fn enter_lane(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    mint: Pubkey,
    decoded_pool: Option<Pubkey>,
    lane: Lane,
    require_decoded_pool: bool,
) -> anyhow::Result<()> {
    let ctx = load_enter_ctx(store, rt, mint, lane).await?;
    let size = ctx.size;
    let decision = decide_enter(&ctx);
    match decision {
        EnterDecision::WouldBuy => {
            if !claim_mint(store, mint, lane, decoded_pool).await? {
                store
                    .insert_tape("skip", "corroborate", Some(&mint))
                    .await?;
                return Ok(());
            }
            save_pack_candidate(store, mint, lane, decoded_pool).await?;
            store.insert_tape("skip", "would_buy", Some(&mint)).await?;
        }
        EnterDecision::Skip(reason) => {
            store.insert_tape("skip", reason, Some(&mint)).await?;
        }
        EnterDecision::Buy => {
            let snap = rt.snapshot();
            let pool = if require_decoded_pool {
                match decoded_pool.filter(|p| *p != Pubkey::default()) {
                    Some(p) => p,
                    None => {
                        store
                            .insert_tape("skip", "pool_missing", Some(&mint))
                            .await?;
                        return Ok(());
                    }
                }
            } else {
                let resolved = match exec.resolve_pool(mint).await {
                    Ok(pool) => pool,
                    Err(_) => None,
                };
                let pool = resolved.unwrap_or_else(|| decoded_pool.unwrap_or_default());
                if pool == Pubkey::default() {
                    store
                        .insert_tape("skip", "pool_missing", Some(&mint))
                        .await?;
                    return Ok(());
                }
                pool
            };
            if !claim_mint(store, mint, lane, Some(pool)).await? {
                store
                    .insert_tape("skip", "corroborate", Some(&mint))
                    .await?;
                return Ok(());
            }
            store.mark_attempted(&mint).await?;
            match exec.buy(pool, mint, lamports(size)).await {
                Ok(_) => {
                    store.insert_tape("buy", "filled", Some(&mint)).await?;
                    store.mark_bought(&mint).await?;
                    save_pack_candidate(store, mint, lane, Some(pool)).await?;
                    let (entry, tokens) = match exec.last_buy_tokens() {
                        Some(t) if t.is_finite() && t > 0.0 => (size / t, t),
                        _ => entry_tokens_from_mark(exec.mark_price(pool).await, size),
                    };
                    let decimals = exec
                        .token_decimals(mint)
                        .await
                        .unwrap_or(crate::exec::DEFAULT_TOKEN_DECIMALS);
                    let now = unix_now();
                    let legs = snap.exit.tp_legs.len().max(1);
                    store
                        .save_position(&OpenPosition {
                            mint,
                            pool,
                            exit: snap.exit,
                            token_decimals: if decimals == 0 {
                                crate::exec::DEFAULT_TOKEN_DECIMALS
                            } else {
                                decimals
                            },
                            marks: PositionMarks {
                                entry_price: entry,
                                mark_price: entry,
                                peak_price: entry,
                                opened_at_unix: now,
                                now_unix: now,
                                original_tokens: tokens,
                                remaining_tokens: tokens,
                                legs_fired: vec![false; legs],
                                seatbelt_fired_at_unix: None,
                                metro_peels: 0,
                                last_metro_at_unix: None,
                                metro_high: None,
                                runner_tokens: None,
                            },
                            lane: lane.as_str().to_string(),
                        })
                        .await?;
                }
                Err(e) => {
                    if crate::exec::pumpswap::is_unsupported_pool_err(&e) {
                        store
                            .insert_tape("skip", "unsupported_pool", Some(&mint))
                            .await?;
                    } else {
                        store.insert_tape("fail", "buy_fail", Some(&mint)).await?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn claim_reason(lane: Lane) -> &'static str {
    match lane {
        Lane::LeftoverEarly => "leftover_create",
        _ => "pack_first_buy",
    }
}

async fn claim_mint(
    store: &Store,
    mint: Pubkey,
    lane: Lane,
    pool: Option<Pubkey>,
) -> anyhow::Result<bool> {
    store
        .try_claim_candidate(&mint, lane.as_str(), claim_reason(lane), pool)
        .await
}

async fn save_pack_candidate(
    store: &Store,
    mint: Pubkey,
    lane: Lane,
    pool: Option<Pubkey>,
) -> anyhow::Result<()> {
    if matches!(lane, Lane::LeftoverEarly) {
        return Ok(());
    }
    store
        .save_candidate(&CandidateRow {
            mint,
            owner_lane: lane.as_str().to_string(),
            corroboration: "pack_first_buy".to_string(),
            pool,
            dev: None,
            state: "open".to_string(),
        })
        .await
}

async fn flatten_withdraw(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    pool: Pubkey,
) -> anyhow::Result<()> {
    let opens = store.load_open_positions().await?;
    for pos in opens {
        if should_flatten_withdraw(&pool, Some(&pos.pool)) {
            flatten_mint(store, rt, exec, pos.mint, ExitReason::Withdraw).await?;
        }
    }
    Ok(())
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Fill size is estimated as `buy_sol / mark`. A missing, non-finite, or
/// non-positive mark still opens a 1-token bag at `buy_sol` so metronome
/// and Withdraw have a row instead of orphaning the fill.
fn entry_tokens_from_mark(mark: anyhow::Result<f64>, buy_sol: f64) -> (f64, f64) {
    match mark {
        Ok(m) if m.is_finite() && m > 0.0 => (m, buy_sol / m),
        _ => (buy_sol, 1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{MockExec, SwapExec};
    use crate::follow::{seed_launcher, HopKnobs};
    use crate::runtime::RuntimeState;
    use crate::store::Store;
    use crate::types::{exit_profile_for_mode, ExitMode};
    use async_trait::async_trait;

    struct DelayExec {
        inner: MockExec,
        delay: std::time::Duration,
    }

    #[async_trait]
    impl SwapExec for DelayExec {
        async fn resolve_pool(&self, mint: Pubkey) -> anyhow::Result<Option<Pubkey>> {
            self.inner.resolve_pool(mint).await
        }
        async fn buy(&self, pool: Pubkey, mint: Pubkey, lamports: u64) -> anyhow::Result<String> {
            tokio::time::sleep(self.delay).await;
            self.inner.buy(pool, mint, lamports).await
        }
        async fn sell(
            &self,
            pool: Pubkey,
            mint: Pubkey,
            tokens: u64,
            min_out: u64,
        ) -> anyhow::Result<String> {
            self.inner.sell(pool, mint, tokens, min_out).await
        }
        async fn mark_price(&self, pool: Pubkey) -> anyhow::Result<f64> {
            self.inner.mark_price(pool).await
        }
    }

    fn pk(n: u8) -> Pubkey {
        let mut a = [0u8; 32];
        a[31] = n;
        Pubkey::new_from_array(a)
    }

    fn temp_store() -> (tempfile::NamedTempFile, String) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", file.path().display());
        (file, url)
    }

    fn open_bag(mint: Pubkey, pool: Pubkey) -> OpenPosition {
        let now = unix_now();
        OpenPosition {
            mint,
            pool,
            exit: exit_profile_for_mode(ExitMode::Metronome).unwrap(),
            token_decimals: 6,
            marks: PositionMarks {
                entry_price: 1.0,
                mark_price: 1.0,
                peak_price: 1.0,
                opened_at_unix: now,
                now_unix: now,
                original_tokens: 100.0,
                remaining_tokens: 100.0,
                legs_fired: vec![false],
                seatbelt_fired_at_unix: None,
                metro_peels: 0,
                last_metro_at_unix: None,
                metro_high: None,
                runner_tokens: None,
            },
            lane: DEFAULT_LANE.to_string(),
        }
    }

    #[tokio::test]
    async fn armed_create_pool_dry_run_tapes_would_buy_without_buy() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let pool = pk(7);
        store
            .upsert_armed(&ArmedMint {
                mint,
                curve: None,
                launcher: pk(1),
                ts_unix: 1,
            })
            .await
            .unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        assert!(rt.snapshot().dry_run);
        let exec = MockExec {
            pool: Some(pool),
            ..MockExec::default()
        };

        on_decoded(
            Decoded::Pool(PoolOp::CreatePool { mint, pool }),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        assert!(
            exec.buy_calls.lock().unwrap().is_empty(),
            "dry-run must not call buy()"
        );
        assert!(!store.is_attempted(&mint).await.unwrap());
        let tape = store.load_tape().await.unwrap();
        assert!(
            tape.iter().any(|t| t.reason == "would_buy"),
            "expected would_buy tape, got {tape:?}"
        );
    }

    #[tokio::test]
    async fn create_pool_stale_tapes_skip_without_buy() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let pool = pk(7);
        store
            .upsert_armed(&ArmedMint {
                mint,
                curve: None,
                launcher: pk(1),
                ts_unix: 1,
            })
            .await
            .unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        let exec = MockExec {
            pool: Some(pool),
            ..MockExec::default()
        };

        on_decoded(
            Decoded::Pool(PoolOp::CreatePool { mint, pool }),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            false,
        )
        .await
        .unwrap();

        assert!(exec.buy_calls.lock().unwrap().is_empty());
        let tape = store.load_tape().await.unwrap();
        assert!(
            tape.iter().any(|t| t.kind == "skip" && t.reason == "stale"),
            "expected skip/stale, got {tape:?}"
        );
        assert!(!store.is_attempted(&mint).await.unwrap());
        assert!(!store.is_bought(&mint).await.unwrap());
    }

    #[tokio::test]
    async fn leftover_create_pool_rotates_other_mint_on_leftover_lane() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint_a = pk(8);
        let pool_a = pk(6);
        let pack_mint = pk(5);
        let pack_pool = pk(4);
        let mint_b = pk(9);
        let pool_b = pk(7);
        store
            .save_position(&open_bag(mint_a, pool_a))
            .await
            .unwrap();
        store
            .save_position(&open_bag_lane(pack_mint, pack_pool, "pack_a"))
            .await
            .unwrap();
        store
            .upsert_armed(&ArmedMint {
                mint: mint_b,
                curve: None,
                launcher: pk(1),
                ts_unix: 1,
            })
            .await
            .unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        rt.set_dry_run(false);
        let exec = MockExec {
            pool: Some(pool_b),
            mark: 0.001,
            ..MockExec::default()
        };

        on_decoded(
            Decoded::Pool(PoolOp::CreatePool {
                mint: mint_b,
                pool: pool_b,
            }),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        let sells = exec.sell_calls.lock().unwrap().clone();
        assert!(
            sells.iter().any(|s| s.0 == pool_a && s.1 == mint_a),
            "leftover hop must flatten mint A, sells={sells:?}"
        );
        assert!(
            !sells.iter().any(|s| s.1 == pack_mint),
            "must not flatten an open pack_a bag, sells={sells:?}"
        );
        assert!(
            !sells.iter().any(|s| s.1 != mint_a && s.1 != mint_b),
            "must not flatten_all, sells={sells:?}"
        );
        let tape = store.load_tape().await.unwrap();
        assert!(
            !tape.iter().any(|t| t.reason == "in_flight"),
            "must not skip in_flight after leftover rotation, tape={tape:?}"
        );
        let buys = exec.buy_calls.lock().unwrap().clone();
        assert_eq!(buys.len(), 1);
        assert_eq!(buys[0].0, pool_b);
        assert_eq!(buys[0].1, mint_b);
        let opens = store.load_open_positions().await.unwrap();
        assert!(
            opens.iter().all(|p| p.mint != mint_a),
            "mint A must be flat"
        );
        assert!(opens
            .iter()
            .any(|p| p.mint == mint_b && p.lane == "leftover_early"));
        assert!(
            opens
                .iter()
                .any(|p| p.mint == pack_mint && p.lane == "pack_a"),
            "pack_a bag must survive leftover rotation"
        );
    }

    #[tokio::test]
    async fn leftover_unarmed_create_pool_does_not_flatten_open_bag() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint_a = pk(8);
        let pool_a = pk(6);
        let mint_b = pk(9);
        let pool_b = pk(7);
        store
            .save_position(&open_bag(mint_a, pool_a))
            .await
            .unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        rt.set_dry_run(false);
        let exec = MockExec {
            pool: Some(pool_b),
            mark: 0.001,
            ..MockExec::default()
        };

        on_decoded(
            Decoded::Pool(PoolOp::CreatePool {
                mint: mint_b,
                pool: pool_b,
            }),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        assert!(
            exec.sell_calls.lock().unwrap().is_empty(),
            "unarmed CreatePool must not dump leftover bag A"
        );
        assert!(exec.buy_calls.lock().unwrap().is_empty());
        let tape = store.load_tape().await.unwrap();
        assert!(
            tape.iter().any(|t| t.reason == "not_armed"),
            "expected not_armed tape, got {tape:?}"
        );
        let opens = store.load_open_positions().await.unwrap();
        assert!(
            opens.iter().any(|p| p.mint == mint_a),
            "mint A must stay open"
        );
    }

    #[tokio::test]
    async fn leftover_armed_dbc_hop_flattens_old_bag() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint_a = pk(8);
        let pool_a = pk(6);
        let mint_b = pk(9);
        store
            .save_position(&open_bag(mint_a, pool_a))
            .await
            .unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        rt.set_dry_run(false);
        let exec = MockExec {
            pool: Some(pool_a),
            mark: 0.001,
            ..MockExec::default()
        };

        on_decoded(
            Decoded::DbcCreate {
                signer: pk(1),
                mint: mint_b,
                curve: None,
            },
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        let sells = exec.sell_calls.lock().unwrap().clone();
        assert!(
            sells.iter().any(|s| s.0 == pool_a && s.1 == mint_a),
            "armed leftover DBC hop must flatten mint A, sells={sells:?}"
        );
        assert!(exec.buy_calls.lock().unwrap().is_empty());
        let opens = store.load_open_positions().await.unwrap();
        assert!(opens.iter().all(|p| p.mint != mint_a));
        let armed = store.load_armed().await.unwrap();
        assert!(armed.iter().any(|a| a.mint == mint_b));
    }

    #[tokio::test]
    async fn pack_cleanup_while_holding_tapes_withdraw_missed_and_flattens() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let pool = pk(7);
        store
            .save_position(&open_bag_lane(mint, pool, "pack_a"))
            .await
            .unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        rt.set_dry_run(false);
        let exec = MockExec {
            pool: Some(pool),
            mark: 0.001,
            ..MockExec::default()
        };

        on_decoded(
            Decoded::PackCleanup {
                mint,
                deployer: pk(2),
            },
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        let sells = exec.sell_calls.lock().unwrap().clone();
        assert!(
            sells.iter().any(|s| s.1 == mint),
            "cleanup while holding must flatten, sells={sells:?}"
        );
        let tape = store.load_tape().await.unwrap();
        assert!(
            tape.iter().any(|t| t.reason == "withdraw_missed"),
            "expected withdraw_missed tape, got {tape:?}"
        );
        let opens = store.load_open_positions().await.unwrap();
        assert!(opens.iter().all(|p| p.mint != mint));
    }

    #[tokio::test]
    async fn pack_cleanup_without_open_bag_is_noop() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_dry_run(false);
        let exec = MockExec::default();

        on_decoded(
            Decoded::PackCleanup {
                mint: pk(9),
                deployer: pk(2),
            },
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        assert!(exec.sell_calls.lock().unwrap().is_empty());
        let tape = store.load_tape().await.unwrap();
        assert!(
            !tape.iter().any(|t| t.reason == "withdraw_missed"),
            "no bag → no withdraw_missed, got {tape:?}"
        );
    }

    #[tokio::test]
    async fn live_buy_saves_position_even_if_mark_price_errs() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let pool = pk(7);
        store
            .upsert_armed(&ArmedMint {
                mint,
                curve: None,
                launcher: pk(1),
                ts_unix: 1,
            })
            .await
            .unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        rt.set_dry_run(false);
        let exec = MockExec {
            pool: Some(pool),
            mark_err: true,
            ..MockExec::default()
        };

        on_decoded(
            Decoded::Pool(PoolOp::CreatePool { mint, pool }),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        assert!(
            !exec.buy_calls.lock().unwrap().is_empty(),
            "live Buy must send"
        );
        assert!(store.is_bought(&mint).await.unwrap());
        let pos = store
            .load_open_position()
            .await
            .unwrap()
            .expect("fill must persist an open row even if mark_price errs");
        assert_eq!(pos.mint, mint);
        assert_eq!(pos.pool, pool);
        assert_eq!(pos.marks.entry_price, 0.05);
        assert_eq!(pos.marks.mark_price, 0.05);
        assert_eq!(pos.marks.original_tokens, 1.0);
        assert_eq!(pos.marks.remaining_tokens, 1.0);
        assert_eq!(pos.token_decimals, 6);
        let tape = store.load_tape().await.unwrap();
        assert!(
            tape.iter().any(|t| t.kind == "buy" && t.reason == "filled"),
            "landed fill must tape buy/filled, got {tape:?}"
        );
    }

    #[tokio::test]
    async fn leftover_create_pool_buys_lane_size_not_half_sol() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let pool = pk(7);
        store
            .upsert_armed(&ArmedMint {
                mint,
                curve: None,
                launcher: pk(1),
                ts_unix: 1,
            })
            .await
            .unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        rt.set_dry_run(false);
        let exec = MockExec {
            pool: Some(pool),
            mark: 0.001,
            ..MockExec::default()
        };

        on_decoded(
            Decoded::Pool(PoolOp::CreatePool { mint, pool }),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        let buys = exec.buy_calls.lock().unwrap().clone();
        assert_eq!(buys.len(), 1);
        assert_eq!(
            buys[0].2,
            lamports(0.05),
            "leftover send must use lane 0.05 not boot 0.5"
        );
    }

    #[tokio::test]
    async fn same_mint_leftover_and_pack_only_one_buy() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let leftover_pool = pk(7);
        let pack_pool = pk(6);
        store
            .upsert_armed(&ArmedMint {
                mint,
                curve: None,
                launcher: pk(1),
                ts_unix: 1,
            })
            .await
            .unwrap();

        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        rt.set_dry_run(false);
        let exec = DelayExec {
            inner: MockExec {
                pool: Some(leftover_pool),
                mark: 0.001,
                ..MockExec::default()
            },
            delay: std::time::Duration::from_millis(40),
        };

        let leftover = {
            let store = store.clone();
            let rt = rt.clone();
            let knobs = knobs.clone();
            let exec = &exec;
            async move {
                let mut follow = seed_launcher(pk(1), 0);
                on_decoded(
                    Decoded::Pool(PoolOp::CreatePool {
                        mint,
                        pool: leftover_pool,
                    }),
                    &mut follow,
                    &knobs,
                    &store,
                    &rt,
                    exec,
                    true,
                )
                .await
            }
        };
        let pack = {
            let store = store.clone();
            let rt = rt.clone();
            let knobs = knobs.clone();
            let exec = &exec;
            async move {
                let mut follow = seed_launcher(pk(1), 0);
                on_decoded(
                    pack_first_buy(mint, Some(pack_pool)),
                    &mut follow,
                    &knobs,
                    &store,
                    &rt,
                    exec,
                    true,
                )
                .await
            }
        };
        let (a, b) = tokio::join!(leftover, pack);
        a.unwrap();
        b.unwrap();

        let buys = exec.inner.buy_calls.lock().unwrap().clone();
        assert_eq!(buys.len(), 1, "one mint must produce one buy, got {buys:?}");
        let opens = store.load_open_positions().await.unwrap();
        assert_eq!(opens.len(), 1, "one open row, got {opens:?}");
        assert_eq!(opens[0].mint, mint);
    }

    #[tokio::test]
    async fn leftover_would_buy_claims_mint_so_pack_corroborates() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let leftover_pool = pk(7);
        let pack_pool = pk(6);
        store
            .upsert_armed(&ArmedMint {
                mint,
                curve: None,
                launcher: pk(1),
                ts_unix: 1,
            })
            .await
            .unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        assert!(rt.snapshot().dry_run);
        let exec = MockExec {
            pool: Some(leftover_pool),
            ..MockExec::default()
        };

        on_decoded(
            Decoded::Pool(PoolOp::CreatePool {
                mint,
                pool: leftover_pool,
            }),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();
        on_decoded(
            pack_first_buy(mint, Some(pack_pool)),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        assert!(exec.buy_calls.lock().unwrap().is_empty());
        let tape = store.load_tape().await.unwrap();
        let would = tape.iter().filter(|t| t.reason == "would_buy").count();
        assert_eq!(would, 1, "first lane owns, got {tape:?}");
        assert!(
            tape.iter().any(|t| t.reason == "corroborate"),
            "second lane must corroborate, got {tape:?}"
        );
        let cands = store.load_candidates().await.unwrap();
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].owner_lane, "leftover_early");
    }

    #[tokio::test]
    async fn create_pool_uses_decoded_pool_when_resolve_none() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let decoded_pool = pk(7);
        store
            .upsert_armed(&ArmedMint {
                mint,
                curve: None,
                launcher: pk(1),
                ts_unix: 1,
            })
            .await
            .unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        rt.set_dry_run(false);
        let exec = MockExec {
            pool: None,
            mark: 0.001,
            ..MockExec::default()
        };

        on_decoded(
            Decoded::Pool(PoolOp::CreatePool {
                mint,
                pool: decoded_pool,
            }),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        let buys = exec.buy_calls.lock().unwrap().clone();
        assert_eq!(buys.len(), 1);
        assert_eq!(buys[0].0, decoded_pool);
        let pos = store.load_open_position().await.unwrap().unwrap();
        assert_eq!(pos.pool, decoded_pool);
    }

    #[test]
    fn entry_tokens_are_whole_tokens_from_sol_per_token() {
        let (entry, tokens) = entry_tokens_from_mark(Ok(0.001), 0.5);
        assert_eq!(entry, 0.001);
        assert!((tokens - 500.0).abs() < 1e-9);
        assert_eq!(crate::exec::whole_tokens_to_raw(tokens, 6), 500_000_000);
        let (fallback_entry, fallback_tokens) =
            entry_tokens_from_mark(Err(anyhow::anyhow!("x")), 0.5);
        assert_eq!(fallback_entry, 0.5);
        assert_eq!(fallback_tokens, 1.0);
    }

    #[tokio::test]
    async fn withdraw_our_pool_sells_even_if_mark_price_errs() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let pool = pk(7);
        store.save_position(&open_bag(mint, pool)).await.unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_dry_run(false);
        let exec = MockExec {
            pool: Some(pool),
            mark_err: true,
            ..MockExec::default()
        };

        on_decoded(
            Decoded::Pool(PoolOp::Withdraw { pool }),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        let sells = exec.sell_calls.lock().unwrap().clone();
        assert_eq!(sells.len(), 1, "withdraw must sell remaining");
        assert_eq!(sells[0].0, pool);
        assert_eq!(sells[0].1, mint);
        assert_eq!(sells[0].2, 100_000_000);
        assert!(store.load_open_position().await.unwrap().is_none());
        let tape = store.load_tape().await.unwrap();
        assert!(
            tape.iter().any(|t| t.reason == "withdraw"),
            "expected withdraw tape, got {tape:?}"
        );
    }

    fn pack_a_pair() -> (Pubkey, Pubkey) {
        let pair = crate::detect::PackRoster::seeded().packs[0].opener_pairs[0];
        (pair.a, pair.b)
    }

    fn pack_first_buy(mint: Pubkey, pool: Option<Pubkey>) -> Decoded {
        let (atub, mo6) = pack_a_pair();
        Decoded::PackFirstBuy {
            pack: crate::detect::PackId::A,
            evidence: crate::detect::FirstBuyEvidence {
                signers: vec![atub, mo6],
                mint,
                ata_pre: vec![(atub, 0), (mo6, 0)],
                ata_post: vec![(atub, 1_000), (mo6, 900)],
                sol_delta_negative: true,
                is_pumpswap_buy: true,
                seen_pack_mint: false,
                seen_wallet_mint: false,
            },
            pool,
        }
    }

    fn open_bag_lane(mint: Pubkey, pool: Pubkey, lane: &str) -> OpenPosition {
        let mut bag = open_bag(mint, pool);
        bag.lane = lane.to_string();
        bag
    }

    #[tokio::test]
    async fn pack_first_buy_dry_run_tapes_would_buy_without_leftover_arm() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let pool = pk(7);
        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        let exec = MockExec {
            pool: Some(pool),
            ..MockExec::default()
        };

        on_decoded(
            pack_first_buy(mint, Some(pool)),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        assert!(exec.buy_calls.lock().unwrap().is_empty());
        let tape = store.load_tape().await.unwrap();
        assert!(
            tape.iter()
                .any(|t| t.kind == "signal" && t.reason == "pack_first_buy"),
            "fresh must tape the signal, got {tape:?}"
        );
        assert!(
            tape.iter()
                .any(|t| t.kind == "skip" && t.reason == "would_buy"),
            "expected would_buy tape, got {tape:?}"
        );
        let (atub, mo6) = pack_a_pair();
        assert!(
            !store
                .try_insert_first_buy(crate::detect::PackId::A, &mint, &[atub, mo6])
                .await
                .unwrap(),
            "first-buy rows must be inserted before send"
        );
    }

    #[tokio::test]
    async fn pack_first_buy_stale_tapes_skip_without_first_buy() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let pool = pk(7);
        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        let exec = MockExec {
            pool: Some(pool),
            ..MockExec::default()
        };

        on_decoded(
            pack_first_buy(mint, Some(pool)),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            false,
        )
        .await
        .unwrap();

        assert!(exec.buy_calls.lock().unwrap().is_empty());
        let tape = store.load_tape().await.unwrap();
        assert!(
            tape.iter()
                .any(|t| t.kind == "signal" && t.reason == "pack_first_buy"),
            "stale must still tape the signal, got {tape:?}"
        );
        assert!(
            tape.iter().any(|t| t.kind == "skip" && t.reason == "stale"),
            "expected skip/stale, got {tape:?}"
        );
        assert!(
            !tape.iter().any(|t| t.reason == "would_buy"),
            "stale must not enter, got {tape:?}"
        );
        let (atub, mo6) = pack_a_pair();
        assert!(
            store
                .try_insert_first_buy(crate::detect::PackId::A, &mint, &[atub, mo6])
                .await
                .unwrap(),
            "stale must not reserve first_buy"
        );
    }

    #[tokio::test]
    async fn pack_first_buy_pool_missing_skips() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        rt.set_dry_run(false);
        let exec = MockExec {
            pool: None,
            ..MockExec::default()
        };

        on_decoded(
            pack_first_buy(mint, None),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        assert!(exec.buy_calls.lock().unwrap().is_empty());
        let tape = store.load_tape().await.unwrap();
        assert!(
            tape.iter().any(|t| t.reason == "pool_missing"),
            "expected pool_missing, got {tape:?}"
        );
    }

    #[tokio::test]
    async fn pack_first_buy_rotates_other_mint_on_same_pack_lane() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint_a = pk(8);
        let pool_a = pk(6);
        let mint_b = pk(9);
        let pool_b = pk(7);
        store
            .save_position(&open_bag_lane(mint_a, pool_a, "pack_a"))
            .await
            .unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        rt.set_dry_run(false);
        let exec = MockExec {
            pool: Some(pool_b),
            mark: 0.001,
            ..MockExec::default()
        };

        on_decoded(
            pack_first_buy(mint_b, Some(pool_b)),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        let sells = exec.sell_calls.lock().unwrap().clone();
        assert!(
            sells.iter().any(|s| s.0 == pool_a && s.1 == mint_a),
            "rotation must flatten mint A, sells={sells:?}"
        );
        assert!(
            !sells.iter().any(|s| s.1 != mint_a && s.1 != mint_b),
            "must not flatten_all"
        );
        let buys = exec.buy_calls.lock().unwrap().clone();
        assert_eq!(buys.len(), 1);
        assert_eq!(buys[0].0, pool_b);
        assert_eq!(buys[0].1, mint_b);
        let opens = store.load_open_positions().await.unwrap();
        assert!(
            opens.iter().all(|p| p.mint != mint_a),
            "mint A must be flat"
        );
        assert!(opens.iter().any(|p| p.mint == mint_b && p.lane == "pack_a"));
    }

    struct UnsupportedExec {
        inner: MockExec,
    }

    #[async_trait]
    impl SwapExec for UnsupportedExec {
        async fn resolve_pool(&self, mint: Pubkey) -> anyhow::Result<Option<Pubkey>> {
            self.inner.resolve_pool(mint).await
        }
        async fn buy(&self, pool: Pubkey, mint: Pubkey, lamports: u64) -> anyhow::Result<String> {
            self.inner
                .buy_calls
                .lock()
                .unwrap()
                .push((pool, mint, lamports));
            anyhow::bail!("{}", crate::exec::pumpswap::UNSUPPORTED_POOL);
        }
        async fn sell(
            &self,
            pool: Pubkey,
            mint: Pubkey,
            tokens: u64,
            min_out: u64,
        ) -> anyhow::Result<String> {
            self.inner.sell(pool, mint, tokens, min_out).await
        }
        async fn mark_price(&self, pool: Pubkey) -> anyhow::Result<f64> {
            self.inner.mark_price(pool).await
        }
    }

    #[tokio::test]
    async fn unsupported_pool_tapes_skip_and_does_not_save_position() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let pool = pk(7);
        store
            .upsert_armed(&ArmedMint {
                mint,
                curve: None,
                launcher: pk(1),
                ts_unix: 1,
            })
            .await
            .unwrap();

        let mut follow = seed_launcher(pk(1), 0);
        let knobs = HopKnobs::default();
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_armed(true);
        rt.set_dry_run(false);
        let exec = UnsupportedExec {
            inner: MockExec {
                pool: Some(pool),
                mark: 0.001,
                ..MockExec::default()
            },
        };

        on_decoded(
            Decoded::Pool(PoolOp::CreatePool { mint, pool }),
            &mut follow,
            &knobs,
            &store,
            &rt,
            &exec,
            true,
        )
        .await
        .unwrap();

        assert!(store.load_open_position().await.unwrap().is_none());
        assert!(!store.is_bought(&mint).await.unwrap());
        let tape = store.load_tape().await.unwrap();
        assert!(
            tape.iter()
                .any(|t| t.kind == "skip" && t.reason == "unsupported_pool"),
            "expected skip/unsupported_pool, got {tape:?}"
        );
        assert!(
            !tape
                .iter()
                .any(|t| t.reason == "buy_fail" || t.kind == "buy"),
            "unsupported pool must not look like a fill, got {tape:?}"
        );
    }
}
