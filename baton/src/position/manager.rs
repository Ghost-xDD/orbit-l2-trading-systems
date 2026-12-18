use crate::exec::{min_out_lamports, whole_tokens_to_raw, SwapExec};
use crate::position::decide::{decide_exit, ExitAction, ExitReason};
use crate::runtime::RuntimeState;
use crate::store::{OpenPosition, Store};
use solana_sdk::pubkey::Pubkey;
use std::time::{SystemTime, UNIX_EPOCH};

const MARK_HAIRCUT: f64 = 0.50;
/// Manual/Withdraw dump: 1 lamport. Entry-based haircut is unusable after a rug.
const FORCE_CLOSE_MIN_OUT: u64 = 1;

pub fn min_out_for_reason(
    reason: &ExitReason,
    last_mark: f64,
    entry: f64,
    tokens: f64,
) -> u64 {
    match reason {
        ExitReason::Manual
        | ExitReason::Withdraw
        | ExitReason::HardStop
        | ExitReason::MaxHold => FORCE_CLOSE_MIN_OUT,
        _ => min_out_lamports(last_mark, entry, tokens, MARK_HAIRCUT),
    }
}

/// Emergency tip (entry, Withdraw, rotation, Kill, force-close). Runtime `jito_tip_sol` is the live value.
pub const EMERGENCY_TIP_SOL: f64 = 0.001;
/// Routine tip (safety clip, metronome). Runtime `jito_tip_routine_sol` is the live value.
pub const ROUTINE_TIP_SOL: f64 = 0.0001;

pub fn mark_interval_ms(seatbelt_fired: bool, held_ms: u64) -> u64 {
    if seatbelt_fired || held_ms >= 90_000 {
        1000
    } else {
        300
    }
}

/// Lamports for a sell: emergency for Manual/Withdraw (Kill/rotation use Manual); routine for TpLeg/Metro.
pub fn tip_lamports_for(reason: &ExitReason) -> u64 {
    match reason {
        ExitReason::TpLeg(_) | ExitReason::Metro => crate::config::lamports(ROUTINE_TIP_SOL),
        ExitReason::Manual | ExitReason::Withdraw => crate::config::lamports(EMERGENCY_TIP_SOL),
        _ => crate::config::lamports(EMERGENCY_TIP_SOL),
    }
}

/// Prefer RuntimeState dual-tip fields (emergency vs routine).
pub fn tip_lamports_for_state(reason: &ExitReason, rt: &RuntimeState) -> u64 {
    let snap = rt.snapshot();
    match reason {
        ExitReason::TpLeg(_) | ExitReason::Metro => {
            crate::config::lamports(snap.jito_tip_routine_sol)
        }
        ExitReason::Manual | ExitReason::Withdraw => crate::config::lamports(snap.jito_tip_sol),
        _ => crate::config::lamports(snap.jito_tip_sol),
    }
}

pub async fn tick_open(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
) -> anyhow::Result<()> {
    tick_opens(store, rt, exec).await
}

pub async fn tick_opens(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
) -> anyhow::Result<()> {
    let positions = store.load_open_positions().await?;
    for pos in positions {
        tick_one(store, rt, exec, pos).await?;
    }
    Ok(())
}

async fn tick_one(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    mut pos: OpenPosition,
) -> anyhow::Result<()> {
    let now = unix_now();
    let last_mark = pos.marks.mark_price;
    let entry = pos.marks.entry_price;
    match exec.mark_price(pos.pool).await {
        Ok(mark) => {
            pos.marks.mark_price = mark;
            pos.marks.peak_price = pos.marks.peak_price.max(mark);
            pos.marks.now_unix = now;
            match decide_exit(&pos.exit, &pos.marks) {
                ExitAction::None => store.save_position(&pos).await?,
                ExitAction::Sell { tokens, reason } => {
                    let min_out = min_out_for_reason(&reason, mark, entry, tokens);
                    execute_sell(
                        store, rt, exec, &mut pos, tokens, min_out, &reason, now, mark,
                    )
                    .await?;
                }
            }
        }
        Err(_) => {
            let remaining = pos.marks.remaining_tokens;
            let min_out = min_out_for_reason(
                &ExitReason::Manual,
                last_mark,
                entry,
                remaining,
            );
            execute_sell(
                store,
                rt,
                exec,
                &mut pos,
                remaining,
                min_out,
                &ExitReason::Manual,
                now,
                last_mark.max(entry),
            )
            .await?;
        }
    }
    Ok(())
}

pub async fn flatten_open(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    reason: ExitReason,
) -> anyhow::Result<()> {
    let Some(pos) = store.load_open_position().await? else {
        return Ok(());
    };
    flatten_loaded(store, rt, exec, pos, reason).await
}

/// Flatten one mint's open bag. Does not flatten other mints. No-op if already flat.
pub async fn flatten_mint(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    mint: Pubkey,
    reason: ExitReason,
) -> anyhow::Result<()> {
    let Some(pos) = store
        .load_open_positions()
        .await?
        .into_iter()
        .find(|p| p.mint == mint)
    else {
        return Ok(());
    };
    flatten_loaded(store, rt, exec, pos, reason).await
}

pub async fn flatten_all(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    reason: ExitReason,
) -> anyhow::Result<()> {
    let positions = store.load_open_positions().await?;
    for pos in positions {
        flatten_loaded(store, rt, exec, pos, reason.clone()).await?;
    }
    Ok(())
}

async fn flatten_loaded(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    mut pos: OpenPosition,
    reason: ExitReason,
) -> anyhow::Result<()> {
    if rt.snapshot().dry_run {
        store
            .insert_tape("flat", "would_sell", Some(&pos.mint))
            .await?;
        store.close_position(&pos.mint).await?;
        return Ok(());
    }
    let now = unix_now();
    let last_mark = pos.marks.mark_price;
    let entry = pos.marks.entry_price;
    let remaining = pos.marks.remaining_tokens;
    let (mark, min_out_mark) = match exec.mark_price(pos.pool).await {
        Ok(mark) => {
            pos.marks.mark_price = mark;
            pos.marks.peak_price = pos.marks.peak_price.max(mark);
            (mark, mark)
        }
        Err(_) => (last_mark.max(entry), last_mark),
    };
    pos.marks.now_unix = now;
    // Force-close / withdraw: pool may be rugged. Haircut vs entry still
    // asked for 0.01 SOL out of a 2662-lamport quote (BuySlippage 6040).
    let min_out = min_out_for_reason(&reason, min_out_mark, entry, remaining);
    execute_sell(
        store, rt, exec, &mut pos, remaining, min_out, &reason, now, mark,
    )
    .await
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn tokens_u64(tokens: f64, decimals: u8) -> u64 {
    whole_tokens_to_raw(tokens, decimals)
}

async fn execute_sell(
    store: &Store,
    rt: &RuntimeState,
    exec: &dyn SwapExec,
    pos: &mut OpenPosition,
    tokens: f64,
    min_out: u64,
    reason: &ExitReason,
    now: i64,
    mark: f64,
) -> anyhow::Result<()> {
    let tokens_u = tokens_u64(tokens, pos.token_decimals);
    if tokens_u == 0 {
        store.insert_tape("skip", "dust", Some(&pos.mint)).await?;
        store.close_position(&pos.mint).await?;
        return Ok(());
    }
    let tip = tip_lamports_for_state(reason, rt);
    match exec
        .sell_with_tip(pos.pool, pos.mint, tokens_u, min_out, tip)
        .await
    {
        Ok(_) => {
            apply_sell_fill(pos, tokens, reason, now, mark);
            store
                .insert_tape("sell", reason.label(), Some(&pos.mint))
                .await?;
            if pos.marks.remaining_tokens <= 1e-12 {
                store.close_position(&pos.mint).await?;
            } else {
                store.save_position(pos).await?;
            }
        }
        Err(error) => {
            let error = crate::redact_error_urls(&format!("{error:#}"));
            tracing::warn!(error = %error, mint = %pos.mint, "sell failed");
            store
                .insert_tape("fail", "sell_fail", Some(&pos.mint))
                .await?;
            if matches!(reason, ExitReason::Manual | ExitReason::Withdraw) {
                anyhow::bail!("sell_fail");
            }
        }
    }
    Ok(())
}

fn apply_sell_fill(pos: &mut OpenPosition, tokens: f64, reason: &ExitReason, now: i64, mark: f64) {
    pos.marks.remaining_tokens = (pos.marks.remaining_tokens - tokens).max(0.0);
    pos.marks.mark_price = mark;
    pos.marks.peak_price = pos.marks.peak_price.max(mark);
    pos.marks.now_unix = now;
    match reason {
        ExitReason::TpLeg(i) => {
            if *i == 0 {
                pos.marks.seatbelt_fired_at_unix = Some(now);
                pos.marks.metro_high = Some(pos.marks.peak_price);
                if pos.marks.runner_tokens.is_none() {
                    pos.marks.runner_tokens = Some(pos.marks.remaining_tokens);
                }
            }
            if let Some(flag) = pos.marks.legs_fired.get_mut(*i) {
                *flag = true;
            }
        }
        ExitReason::Metro => {
            pos.marks.metro_peels += 1;
            pos.marks.last_metro_at_unix = Some(now);
            pos.marks.metro_high = Some(mark);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::MockExec;
    use crate::position::decide::PositionMarks;
    use crate::runtime::RuntimeState;
    use crate::store::{OpenPosition, Store};
    use crate::types::{exit_profile_for_mode, ExitMode};
    use solana_sdk::pubkey::Pubkey;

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
            lane: crate::store::DEFAULT_LANE.to_string(),
        }
    }

    #[test]
    fn mark_interval_is_300_until_seatbelt_or_90s() {
        assert_eq!(mark_interval_ms(false, 0), 300);
        assert_eq!(mark_interval_ms(false, 89_999), 300);
        assert_eq!(mark_interval_ms(false, 90_000), 1000);
        assert_eq!(mark_interval_ms(true, 0), 1000);
        assert_eq!(mark_interval_ms(true, 1_000), 1000);
    }

    #[tokio::test]
    async fn tick_open_seatbelt_at_plus_15_sells_50_pct() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let pool = pk(7);
        store.save_position(&open_bag(mint, pool)).await.unwrap();

        let exec = MockExec {
            pool: Some(pool),
            mark: 1.15,
            ..MockExec::default()
        };
        let rt = RuntimeState::boot(0.5, 0.001);
        tick_open(&store, &rt, &exec).await.unwrap();

        let sells = exec.sell_calls.lock().unwrap().clone();
        assert_eq!(sells.len(), 1, "seatbelt should sell once");
        assert_eq!(sells[0].0, pool);
        assert_eq!(sells[0].1, mint);
        assert_eq!(
            sells[0].2, 50_000_000,
            "50% of original 100 whole tokens at 6 decimals"
        );

        let pos = store
            .load_open_position()
            .await
            .unwrap()
            .expect("stump remains");
        assert!((pos.marks.remaining_tokens - 50.0).abs() < 1e-9);
        assert_eq!(
            pos.marks.runner_tokens,
            Some(pos.marks.remaining_tokens),
            "safety fill must freeze runner_tokens to remaining (50% original on a full clip)"
        );
        assert_eq!(pos.marks.legs_fired.first().copied(), Some(true));
        assert!(pos.marks.seatbelt_fired_at_unix.is_some());
    }

    #[tokio::test]
    async fn flatten_mint_closes_only_that_bag() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint_a = pk(1);
        let mint_b = pk(2);
        let pool_a = pk(11);
        let pool_b = pk(12);
        store
            .save_position(&open_bag(mint_a, pool_a))
            .await
            .unwrap();
        store
            .save_position(&open_bag(mint_b, pool_b))
            .await
            .unwrap();
        let exec = MockExec {
            mark: 1.0,
            ..MockExec::default()
        };
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_dry_run(false);

        flatten_mint(&store, &rt, &exec, mint_a, ExitReason::Manual)
            .await
            .unwrap();

        let sells = exec.sell_calls.lock().unwrap().clone();
        assert_eq!(sells.len(), 1, "only mint A should sell");
        assert_eq!(sells[0].1, mint_a);
        assert_eq!(
            sells[0].3, FORCE_CLOSE_MIN_OUT,
            "manual flatten must not use entry-haircut min_out"
        );
        let opens = store.load_open_positions().await.unwrap();
        assert_eq!(opens.len(), 1);
        assert_eq!(opens[0].mint, mint_b);
    }

    #[tokio::test]
    async fn flatten_all_closes_both_bags() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint_a = pk(1);
        let mint_b = pk(2);
        store
            .save_position(&open_bag(mint_a, pk(11)))
            .await
            .unwrap();
        store
            .save_position(&open_bag(mint_b, pk(12)))
            .await
            .unwrap();
        let exec = MockExec {
            mark: 1.0,
            ..MockExec::default()
        };
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_dry_run(false);

        flatten_all(&store, &rt, &exec, ExitReason::Manual)
            .await
            .unwrap();

        let sells = exec.sell_calls.lock().unwrap().clone();
        assert_eq!(sells.len(), 2);
        let sold: Vec<_> = sells.iter().map(|s| s.1).collect();
        assert!(sold.contains(&mint_a) && sold.contains(&mint_b));
        assert!(store.load_open_positions().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn flatten_mint_second_time_is_noop() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint_a = pk(1);
        let mint_b = pk(2);
        store
            .save_position(&open_bag(mint_a, pk(11)))
            .await
            .unwrap();
        store
            .save_position(&open_bag(mint_b, pk(12)))
            .await
            .unwrap();
        let exec = MockExec {
            mark: 1.0,
            ..MockExec::default()
        };
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_dry_run(false);

        flatten_mint(&store, &rt, &exec, mint_a, ExitReason::Manual)
            .await
            .unwrap();
        flatten_mint(&store, &rt, &exec, mint_a, ExitReason::Manual)
            .await
            .unwrap();

        let sells = exec.sell_calls.lock().unwrap().clone();
        assert_eq!(sells.len(), 1, "second flatten of A must not sell again");
        let opens = store.load_open_positions().await.unwrap();
        assert_eq!(opens.len(), 1);
        assert_eq!(opens[0].mint, mint_b);
    }

    #[tokio::test]
    async fn flatten_dry_run_does_not_call_sell() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint_a = pk(1);
        let mint_b = pk(2);
        store
            .save_position(&open_bag(mint_a, pk(11)))
            .await
            .unwrap();
        store
            .save_position(&open_bag(mint_b, pk(12)))
            .await
            .unwrap();
        let exec = MockExec {
            mark: 1.0,
            ..MockExec::default()
        };
        let rt = RuntimeState::boot(0.5, 0.001);
        assert!(rt.snapshot().dry_run);

        flatten_all(&store, &rt, &exec, ExitReason::Manual)
            .await
            .unwrap();

        assert!(
            exec.sell_calls.lock().unwrap().is_empty(),
            "dry-run must not call exec.sell"
        );
        let tape = store.load_tape().await.unwrap();
        assert!(
            tape.iter().any(|t| t.kind == "flat" || t.reason == "flat"),
            "expected flat tape, got {tape:?}"
        );
        assert!(
            tape.iter()
                .any(|t| t.kind == "would_sell" || t.reason == "would_sell"),
            "expected would_sell tape, got {tape:?}"
        );
        assert!(
            store.load_open_positions().await.unwrap().is_empty(),
            "occupancy still frees in dry-run"
        );
    }

    #[tokio::test]
    async fn tick_opens_seatbelt_both_bags() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint_a = pk(1);
        let mint_b = pk(2);
        store
            .save_position(&open_bag(mint_a, pk(11)))
            .await
            .unwrap();
        store
            .save_position(&open_bag(mint_b, pk(12)))
            .await
            .unwrap();
        let exec = MockExec {
            mark: 1.15,
            ..MockExec::default()
        };
        let rt = RuntimeState::boot(0.5, 0.001);
        tick_opens(&store, &rt, &exec).await.unwrap();
        let sells = exec.sell_calls.lock().unwrap().clone();
        assert_eq!(sells.len(), 2, "both open bags should tick");
        let sold: Vec<_> = sells.iter().map(|s| s.1).collect();
        assert!(sold.contains(&mint_a) && sold.contains(&mint_b));
    }

    #[test]
    fn tip_lamports_for_emergency_vs_routine() {
        assert_eq!(
            tip_lamports_for(&ExitReason::Manual),
            crate::config::lamports(EMERGENCY_TIP_SOL)
        );
        assert_eq!(
            tip_lamports_for(&ExitReason::Withdraw),
            crate::config::lamports(EMERGENCY_TIP_SOL)
        );
        assert_eq!(
            tip_lamports_for(&ExitReason::TpLeg(0)),
            crate::config::lamports(ROUTINE_TIP_SOL)
        );
        assert_eq!(
            tip_lamports_for(&ExitReason::Metro),
            crate::config::lamports(ROUTINE_TIP_SOL)
        );
        assert_eq!(crate::config::lamports(EMERGENCY_TIP_SOL), 1_000_000);
        assert_eq!(crate::config::lamports(ROUTINE_TIP_SOL), 100_000);
    }

    #[tokio::test]
    async fn dust_raw_zero_closes_the_row() {
        let (_file, url) = temp_store();
        let store = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let mut bag = open_bag(mint, pk(7));
        bag.marks.remaining_tokens = 2.13e-7;
        bag.marks.original_tokens = 2.13e-7;
        store.save_position(&bag).await.unwrap();
        let exec = MockExec {
            mark: 1.0,
            ..MockExec::default()
        };
        let rt = RuntimeState::boot(0.5, 0.001);
        rt.set_dry_run(false);
        flatten_mint(&store, &rt, &exec, mint, ExitReason::Manual)
            .await
            .unwrap();
        assert!(exec.sell_calls.lock().unwrap().is_empty());
        assert!(store.load_open_positions().await.unwrap().is_empty());
        let tape = store.load_tape().await.unwrap();
        assert!(
            tape.iter().any(|t| t.kind == "skip" && t.reason == "dust"),
            "expected skip/dust, got {tape:?}"
        );
    }
}
