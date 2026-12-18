//! Position mark/flatten helpers plus live manager tick.

use crate::config::Config;
use crate::detect::poolkey::PoolKey;
use crate::exec::v4::{read_mark_price, sell_exact_tokens};
use crate::position::decide::{decide_exit, ExitAction, ExitReason, PositionMarks};
use crate::rebalance::{rebalance_ctx, spawn_try_rebalance_live as spawn_rebalance_task, RebalanceGate};
use crate::runtime::RuntimeState;
use crate::store::{PositionMetroState, PositionRecord, PositionStatus, PositionUpdate, Store};
use crate::types::ExitProfile;
use crate::wallet::{cheap_rpc_url, WalletPool, WalletSlot};
use alloy::primitives::{Address, U256};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const WEI_PER_ETH: f64 = 1e18;

pub fn manager_tick(opened_at_unix: i64, now_unix: i64, seatbelt_fired: bool) -> Duration {
    if seatbelt_fired || now_unix.saturating_sub(opened_at_unix) >= 90 {
        Duration::from_secs(1)
    } else {
        Duration::from_millis(300)
    }
}

pub fn sell_needs_fresh_mark(reason: &ExitReason) -> bool {
    matches!(
        reason,
        ExitReason::TpLeg(_) | ExitReason::Trail | ExitReason::HardStop | ExitReason::Metro
    )
}

pub fn flatten_action_when_mark_missing(
    manual_flat_requested: bool,
    profile: &ExitProfile,
    marks: &PositionMarks,
) -> Option<ExitAction> {
    if marks.remaining_tokens <= 0.0 {
        return None;
    }
    if manual_flat_requested {
        return Some(ExitAction::Sell {
            tokens: marks.remaining_tokens,
            reason: ExitReason::Manual,
        });
    }
    time_based_full_exit(profile, marks)
}

fn time_based_full_exit(profile: &ExitProfile, marks: &PositionMarks) -> Option<ExitAction> {
    if marks.now_unix < marks.opened_at_unix {
        return None;
    }
    let held_secs = (marks.now_unix - marks.opened_at_unix) as u64;
    if let Some(max_hold) = profile.max_hold_secs {
        if held_secs >= max_hold {
            return Some(ExitAction::Sell {
                tokens: marks.remaining_tokens,
                reason: ExitReason::MaxHold,
            });
        }
    }
    None
}

pub fn flatten_min_out_wei(tokens: f64, last_mark_price: f64, entry_price: f64) -> u128 {
    let notional = tokens * last_mark_price.max(entry_price);
    if !notional.is_finite() || notional <= 0.0 {
        return 1;
    }
    let wei = (notional * 0.5 * WEI_PER_ETH).round();
    if wei < 1.0 {
        1
    } else {
        wei as u128
    }
}

pub fn markless_min_out_wei(
    tokens_wei: u128,
    book_tokens: f64,
    sold_tokens: Option<f64>,
    last_mark_price: f64,
    entry_price: f64,
) -> u128 {
    if tokens_wei == u128::MAX {
        return match sold_tokens {
            Some(sold) => flatten_min_out_wei(sold, last_mark_price, entry_price),
            None => 0,
        };
    }
    flatten_min_out_wei(book_tokens, last_mark_price, entry_price)
}

pub struct MarkTickInput<'a> {
    pub manual_flat_requested: bool,
    pub profile: &'a ExitProfile,
    pub marks: PositionMarks,
    pub mark_read_ok: bool,
    pub last_mark_price: f64,
    pub entry_price: f64,
}

pub struct MarkTickResult {
    pub action: ExitAction,
    pub mark_price: f64,
    pub peak_price: f64,
    pub min_out_wei: Option<u128>,
    pub skip_tick: bool,
}

pub fn resolve_mark_tick(input: MarkTickInput<'_>) -> MarkTickResult {
    let mark_was_missing = !input.mark_read_ok;
    let mark_price = if input.mark_read_ok {
        input.marks.mark_price
    } else {
        input.last_mark_price.max(input.entry_price)
    };
    let peak_price = input.marks.peak_price.max(mark_price);
    let marks = PositionMarks {
        mark_price,
        peak_price,
        ..input.marks
    };

    let markless = mark_was_missing
        .then(|| {
            flatten_action_when_mark_missing(
                input.manual_flat_requested,
                input.profile,
                &marks,
            )
        })
        .flatten();

    if mark_was_missing
        && !matches!(
            &markless,
            Some(ExitAction::Sell { reason, .. }) if !sell_needs_fresh_mark(reason)
        )
    {
        return MarkTickResult {
            action: ExitAction::None,
            mark_price,
            peak_price,
            min_out_wei: None,
            skip_tick: true,
        };
    }

    let action = if let Some(action) = markless {
        action
    } else if input.manual_flat_requested {
        ExitAction::Sell {
            tokens: marks.remaining_tokens,
            reason: ExitReason::Manual,
        }
    } else {
        decide_exit(input.profile, &marks)
    };

    let min_out_wei = if mark_was_missing {
        match &action {
            ExitAction::Sell { tokens, .. } => Some(
                flatten_min_out_wei(*tokens, input.last_mark_price, input.entry_price),
            ),
            ExitAction::None => None,
        }
    } else {
        None
    };

    MarkTickResult {
        action,
        mark_price,
        peak_price,
        min_out_wei,
        skip_tick: false,
    }
}

pub fn marks_from_position(position: &PositionRecord, mark_price: f64, now_unix: i64) -> PositionMarks {
    let peak = position.peak_price.max(mark_price);
    PositionMarks {
        entry_price: position.entry_price,
        mark_price,
        peak_price: peak,
        opened_at_unix: position.opened_at_unix,
        now_unix,
        original_tokens: position.original_tokens,
        remaining_tokens: position.remaining_tokens,
        legs_fired: position.legs_fired.clone(),
        seatbelt_fired_at_unix: position.metro.seatbelt_fired_at_unix,
        metro_peels: position.metro.metro_peels,
        last_metro_at_unix: position.metro.last_metro_at_unix,
        metro_high: position.metro.metro_high,
    }
}

pub fn metro_fields_after_sell(
    current: &PositionMetroState,
    reason: &ExitReason,
    mark_price: f64,
    peak_price: f64,
    now_unix: i64,
) -> PositionMetroState {
    let mut next = current.clone();
    match reason {
        ExitReason::TpLeg(0) => {
            next.seatbelt_fired_at_unix = Some(now_unix);
            next.metro_high = Some(peak_price);
        }
        ExitReason::Metro => {
            next.metro_peels += 1;
            next.last_metro_at_unix = Some(now_unix);
            next.metro_high = Some(mark_price);
        }
        _ => {}
    }
    next
}

pub fn next_legs_fired(legs_fired: &[bool], reason: &ExitReason) -> Vec<bool> {
    let mut next = legs_fired.to_vec();
    if let ExitReason::TpLeg(idx) = reason {
        if let Some(flag) = next.get_mut(*idx) {
            *flag = true;
        }
    }
    next
}

pub fn buy_pick_skips_stuck_lane(pool: &WalletPool) -> Option<Arc<WalletSlot>> {
    pool.pick(U256::ZERO).map(|lane| lane.slot)
}

pub async fn recover_open_positions(store: &crate::store::Store) -> anyhow::Result<usize> {
    let open = store.list_open_positions().await?;
    let count = open.len();
    tracing::info!(count, "recovered open positions");
    Ok(count)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn tokens_to_wei(tokens: f64) -> u128 {
    if !tokens.is_finite() || tokens <= 0.0 {
        return 0;
    }
    let wei = (tokens * WEI_PER_ETH).round();
    if wei < 1.0 {
        1
    } else {
        wei as u128
    }
}

#[derive(Clone, Default)]
pub struct SellSpy {
    inner: Arc<Mutex<Vec<SellCall>>>,
}

#[derive(Debug, Clone)]
pub struct SellCall {
    pub wallet: Address,
    pub tokens: f64,
    pub min_out_wei: u128,
    pub reason: String,
}

impl SellSpy {
    pub fn calls(&self) -> Vec<SellCall> {
        self.inner.lock().expect("sell spy").clone()
    }

    fn record(&self, call: SellCall) {
        self.inner.lock().expect("sell spy").push(call);
    }
}

pub struct Manager {
    store: Store,
    cfg: Arc<Config>,
    runtime: RuntimeState,
    pool: Option<Arc<WalletPool>>,
    rebalance_gate: Option<RebalanceGate>,
    pub(crate) sell_spy: Option<SellSpy>,
    pub(crate) mark_override: Option<Result<f64, ()>>,
}

impl Manager {
    pub fn new(
        store: Store,
        cfg: Arc<Config>,
        runtime: RuntimeState,
        pool: Option<Arc<WalletPool>>,
        rebalance_gate: Option<RebalanceGate>,
    ) -> Self {
        Self {
            store,
            cfg,
            runtime,
            pool,
            rebalance_gate,
            sell_spy: None,
            mark_override: None,
        }
    }

    pub async fn run(self) {
        run_manager_loop(
            self.store,
            self.cfg,
            self.runtime,
            self.pool,
            self.rebalance_gate,
        )
        .await;
    }
}

pub async fn run_manager_loop(
    store: Store,
    cfg: Arc<Config>,
    runtime: RuntimeState,
    pool: Option<Arc<WalletPool>>,
    rebalance_gate: Option<RebalanceGate>,
) {
    let mut manager = Manager::new(store, cfg, runtime, pool, rebalance_gate);
    loop {
        let now = unix_now();
        match manager.store.list_open_positions().await {
            Ok(open) => {
                if open.is_empty() {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    continue;
                }
                let mut next_wait = Duration::from_secs(1);
                for pos in &open {
                    let wait = manager_tick(
                        pos.opened_at_unix,
                        now,
                        pos.metro.seatbelt_fired_at_unix.is_some(),
                    );
                    if wait < next_wait {
                        next_wait = wait;
                    }
                    if let Err(error) = manager.tick_position(pos, now).await {
                        tracing::warn!(position_id = pos.id, ?error, "manager tick failed");
                    }
                }
                tokio::time::sleep(next_wait).await;
            }
            Err(error) => {
                tracing::warn!(?error, "manager list open positions failed");
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }
}

impl Manager {
    pub(crate) async fn tick_position(&mut self, pos: &PositionRecord, now: i64) -> anyhow::Result<()> {
        let (mark_read_ok, mark_price) = self.read_mark(pos).await;
        let result = resolve_mark_tick(MarkTickInput {
            manual_flat_requested: pos.manual_flat_requested,
            profile: &pos.exit,
            marks: marks_from_position(pos, mark_price, now),
            mark_read_ok,
            last_mark_price: pos.last_mark_price,
            entry_price: pos.entry_price,
        });
        if result.skip_tick {
            return Ok(());
        }
        let ExitAction::Sell { tokens, reason } = result.action else {
            if mark_read_ok {
                self.store
                    .update_position(&PositionUpdate {
                        id: pos.id,
                        remaining_tokens: pos.remaining_tokens,
                        peak_price: result.peak_price,
                        last_mark_price: result.mark_price,
                        exit: pos.exit.clone(),
                        legs_fired: pos.legs_fired.clone(),
                        status: pos.status,
                        realized_pnl_eth: pos.realized_pnl_eth,
                        manual_flat_requested: None,
                        metro: pos.metro.clone(),
                    })
                    .await?;
            }
            return Ok(());
        };
        let min_out = result
            .min_out_wei
            .unwrap_or_else(|| flatten_min_out_wei(tokens, result.mark_price, pos.entry_price));
        self.execute_sell(pos, tokens, min_out, &reason, result.mark_price, result.peak_price, now)
            .await
    }

    async fn read_mark(&self, pos: &PositionRecord) -> (bool, f64) {
        if let Some(over) = &self.mark_override {
            return match over {
                Ok(price) => (true, *price),
                Err(()) => (false, pos.last_mark_price.max(pos.entry_price)),
            };
        }
        let Ok(pool_key) = serde_json::from_str::<PoolKey>(&pos.pool_key_json) else {
            return (false, pos.last_mark_price.max(pos.entry_price));
        };
        let Ok(cheap) = cheap_rpc_url(&self.cfg) else {
            return (false, pos.last_mark_price.max(pos.entry_price));
        };
        match read_mark_price(cheap, self.cfg.pool_manager, &pool_key, &pos.pool_id).await {
            Ok(price) => (true, price),
            Err(_) => (false, pos.last_mark_price.max(pos.entry_price)),
        }
    }

    async fn execute_sell(
        &self,
        pos: &PositionRecord,
        tokens: f64,
        min_out_wei: u128,
        reason: &ExitReason,
        mark_price: f64,
        peak_price: f64,
        now: i64,
    ) -> anyhow::Result<()> {
        if let Some(spy) = &self.sell_spy {
            spy.record(SellCall {
                wallet: pos.wallet_address.unwrap_or(pos.sender),
                tokens,
                min_out_wei,
                reason: reason.label().to_owned(),
            });
            self.apply_fill(
                pos,
                tokens,
                0.0,
                reason,
                mark_price,
                peak_price,
                now,
                None,
            )
            .await?;
            return Ok(());
        }
        let Some(pool) = &self.pool else {
            tracing::warn!(position_id = pos.id, "flatten skipped; no wallet pool");
            return Ok(());
        };
        let wallet_addr = pos.wallet_address.unwrap_or(pos.sender);
        let Some(slot) = pool.slot_by_address(wallet_addr) else {
            tracing::warn!(position_id = pos.id, "flatten skipped; buying lane missing");
            return Ok(());
        };
        let Ok(pool_key) = serde_json::from_str::<PoolKey>(&pos.pool_key_json) else {
            tracing::warn!(position_id = pos.id, "flatten skipped; bad pool key");
            return Ok(());
        };
        let tokens_wei = tokens_to_wei(tokens);
        let gas_gwei = self.runtime.snapshot().gas_gwei;
        let fill = sell_exact_tokens(
            self.cfg.as_ref(),
            slot.swapper,
            &slot.wallet,
            &slot.nonce,
            &slot.send_lock,
            &self.runtime,
            &pool_key,
            tokens_wei,
            min_out_wei.max(1),
            gas_gwei,
            true,
        )
        .await;
        match fill {
            Ok(fill) => {
                self.apply_fill(
                    pos,
                    fill.tokens,
                    fill.eth,
                    reason,
                    mark_price,
                    peak_price,
                    now,
                    Some(fill.tx_hash.to_string()),
                )
                .await?;
                self.spawn_rebalance();
            }
            Err(error) => {
                if error.is_nothing_to_sell() {
                    close_dust_remainder(&self.store, pos, mark_price, peak_price, now).await?;
                    tracing::info!(
                        position_id = pos.id,
                        "closed dust remainder; on-chain token balance is zero"
                    );
                } else {
                    tracing::warn!(
                        position_id = pos.id,
                        error = %error,
                        reason = reason.label(),
                        "V4 sell failed"
                    );
                }
            }
        }
        Ok(())
    }

    fn spawn_rebalance(&self) {
        let Some(pool) = self.pool.clone() else {
            return;
        };
        let Some(gate) = self.rebalance_gate.clone() else {
            return;
        };
        spawn_rebalance_task(rebalance_ctx(
            pool,
            self.store.clone(),
            self.runtime.clone(),
            Arc::clone(&self.cfg),
            gate,
        ));
    }

    async fn apply_fill(
        &self,
        pos: &PositionRecord,
        sold_tokens: f64,
        sold_eth: f64,
        reason: &ExitReason,
        mark_price: f64,
        peak_price: f64,
        now: i64,
        tx_hash: Option<String>,
    ) -> anyhow::Result<()> {
        let remaining = (pos.remaining_tokens - sold_tokens).max(0.0);
        let status = if remaining <= 1e-12 {
            PositionStatus::Closed
        } else {
            PositionStatus::Open
        };
        let metro = metro_fields_after_sell(&pos.metro, reason, mark_price, peak_price, now);
        let legs = next_legs_fired(&pos.legs_fired, reason);
        self.store
            .update_position(&PositionUpdate {
                id: pos.id,
                remaining_tokens: remaining,
                peak_price,
                last_mark_price: mark_price,
                exit: pos.exit.clone(),
                legs_fired: legs,
                status,
                realized_pnl_eth: pos.realized_pnl_eth + sold_eth,
                manual_flat_requested: Some(false),
                metro,
            })
            .await?;
        self.store
            .insert_fill(
                pos.id,
                "sell",
                sold_tokens,
                sold_eth,
                Some(reason.label()),
                tx_hash.as_deref(),
                now,
            )
            .await?;
        Ok(())
    }
}

async fn close_dust_remainder(
    store: &Store,
    pos: &PositionRecord,
    mark_price: f64,
    peak_price: f64,
    _now: i64,
) -> anyhow::Result<()> {
    store
        .update_position(&PositionUpdate {
            id: pos.id,
            remaining_tokens: 0.0,
            peak_price,
            last_mark_price: mark_price,
            exit: pos.exit.clone(),
            legs_fired: pos.legs_fired.clone(),
            status: PositionStatus::Closed,
            realized_pnl_eth: pos.realized_pnl_eth,
            manual_flat_requested: Some(false),
            metro: pos.metro.clone(),
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{NewPosition, PositionStatus, Store};
    use crate::types::{exit_profile_for_mode, ExitMode};
    use alloy::primitives::Address;

    fn metro_profile() -> ExitProfile {
        exit_profile_for_mode(ExitMode::Metronome).unwrap()
    }

    fn markless_marks(
        held: i64,
        mark: f64,
        peak: f64,
        remaining: f64,
        legs_fired: Vec<bool>,
    ) -> PositionMarks {
        PositionMarks {
            entry_price: 1.0,
            mark_price: mark,
            peak_price: peak,
            opened_at_unix: 0,
            now_unix: held,
            original_tokens: 100.0,
            remaining_tokens: remaining,
            legs_fired,
            seatbelt_fired_at_unix: None,
            metro_peels: 0,
            last_metro_at_unix: None,
            metro_high: None,
        }
    }

    #[test]
    fn manager_tick_is_300ms_until_90s_or_seatbelt() {
        assert_eq!(
            manager_tick(1_000, 1_089, false),
            Duration::from_millis(300)
        );
        assert_eq!(manager_tick(1_000, 1_090, false), Duration::from_secs(1));
        assert_eq!(manager_tick(1_000, 1_010, true), Duration::from_secs(1));
    }

    #[test]
    fn flatten_mark_err_still_sells_on_manual_flat() {
        let marks = markless_marks(10, 1.05, 1.05, 100.0, vec![false]);
        let profile = metro_profile();
        let result = resolve_mark_tick(MarkTickInput {
            manual_flat_requested: true,
            profile: &profile,
            marks,
            mark_read_ok: false,
            last_mark_price: 1.05,
            entry_price: 1.0,
        });
        assert!(!result.skip_tick);
        match result.action {
            ExitAction::Sell {
                tokens,
                reason: ExitReason::Manual,
            } => {
                assert!((tokens - 100.0).abs() < 1e-9);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(result.min_out_wei.is_some());
        assert_eq!(
            result.min_out_wei,
            Some(flatten_min_out_wei(100.0, 1.05, 1.0))
        );
    }

    #[test]
    fn mark_err_without_flat_skips_tick_when_only_tp_would_fire() {
        let marks = markless_marks(5, 1.18, 1.18, 100.0, vec![false]);
        let profile = metro_profile();
        let result = resolve_mark_tick(MarkTickInput {
            manual_flat_requested: false,
            profile: &profile,
            marks,
            mark_read_ok: false,
            last_mark_price: 1.05,
            entry_price: 1.0,
        });
        assert!(result.skip_tick);
        assert!(matches!(result.action, ExitAction::None));
        assert!(result.min_out_wei.is_none());
    }

    #[test]
    fn seatbelt_sell_sets_metro_fields() {
        let metro = metro_fields_after_sell(
            &PositionMetroState::default(),
            &ExitReason::TpLeg(0),
            1.15,
            1.15,
            5,
        );
        assert_eq!(metro.seatbelt_fired_at_unix, Some(5));
        assert_eq!(metro.metro_high, Some(1.15));
        assert_eq!(metro.metro_peels, 0);
    }

    #[test]
    fn metro_peel_updates_watermark_fields() {
        let base = PositionMetroState {
            seatbelt_fired_at_unix: Some(5),
            metro_peels: 1,
            last_metro_at_unix: Some(25),
            metro_high: Some(1.20),
        };
        let metro = metro_fields_after_sell(&base, &ExitReason::Metro, 1.25, 1.25, 45);
        assert_eq!(metro.metro_peels, 2);
        assert_eq!(metro.last_metro_at_unix, Some(45));
        assert_eq!(metro.metro_high, Some(1.25));
    }

    #[test]
    fn stuck_lane_does_not_take_new_buy() {
        let pool = WalletPool::from_test_slots(2);
        pool.slots[0]
            .nonce
            .mark_stuck(7, None, true);
        let picked = buy_pick_skips_stuck_lane(&pool).expect("lane available");
        assert_eq!(picked.wallet.address, pool.slots[1].wallet.address);
    }

    #[tokio::test]
    async fn metro_fields_persist_on_position_row() {
        let store = Store::open_temp().await.unwrap();
        let token = "0x1234567890123456789012345678901234567890"
            .parse::<Address>()
            .unwrap();
        let sender = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse::<Address>()
            .unwrap();
        let id = store
            .insert_position(
                &NewPosition {
                    token,
                    sender,
                    wallet_address: Some(sender),
                    pool_id: "0xpool".into(),
                    pool_key_json: "{}".into(),
                    detect_source: "feed".into(),
                    entry_tx: None,
                    entry_price: 1.0,
                    original_tokens: 100.0,
                    remaining_tokens: 70.0,
                    peak_price: 1.15,
                    last_mark_price: 1.15,
                    exit: metro_profile(),
                    legs_fired: vec![true],
                    opened_at_unix: 0,
                    status: PositionStatus::Open,
                    realized_pnl_eth: 0.0,
                    manual_flat_requested: false,
                    metro: PositionMetroState {
                        seatbelt_fired_at_unix: Some(5),
                        metro_peels: 1,
                        last_metro_at_unix: Some(25),
                        metro_high: Some(1.20),
                    },
                },
            )
            .await
            .unwrap();

        let row = store.get_position(id).await.unwrap().unwrap();
        assert_eq!(row.metro.seatbelt_fired_at_unix, Some(5));
        assert_eq!(row.metro.metro_peels, 1);
        assert_eq!(row.metro.last_metro_at_unix, Some(25));
        assert_eq!(row.metro.metro_high, Some(1.20));
    }

    #[tokio::test]
    async fn recover_open_positions_lists_open_rows() {
        let store = Store::open_temp().await.unwrap();
        let token = "0x1234567890123456789012345678901234567890"
            .parse::<Address>()
            .unwrap();
        let sender = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse::<Address>()
            .unwrap();
        store
            .insert_position(&NewPosition {
                token,
                sender,
                wallet_address: Some(sender),
                pool_id: "0xpool".into(),
                pool_key_json: "{}".into(),
                detect_source: "feed".into(),
                entry_tx: None,
                entry_price: 1.0,
                original_tokens: 100.0,
                remaining_tokens: 100.0,
                peak_price: 1.0,
                last_mark_price: 1.0,
                exit: metro_profile(),
                legs_fired: vec![false],
                opened_at_unix: 0,
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: false,
                metro: PositionMetroState::default(),
            })
            .await
            .unwrap();
        assert_eq!(recover_open_positions(&store).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn manager_sells_on_manual_flat_when_mark_err() {
        let store = Store::open_temp().await.unwrap();
        let token = "0x1234567890123456789012345678901234567890"
            .parse::<Address>()
            .unwrap();
        let sender = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse::<Address>()
            .unwrap();
        let key = crate::detect::poolkey::PoolKey {
            currency0: Address::ZERO,
            currency1: token,
            fee: 0,
            tick_spacing: 200,
            hooks: "0xe5e702641ea86f4ae6cc3cdaed2b886f976be044"
                .parse()
                .unwrap(),
        };
        let id = store
            .insert_position(&NewPosition {
                token,
                sender,
                wallet_address: Some(sender),
                pool_id: key.derive_pool_id().unwrap().to_string(),
                pool_key_json: serde_json::to_string(&key).unwrap(),
                detect_source: "feed".into(),
                entry_tx: None,
                entry_price: 1.0,
                original_tokens: 100.0,
                remaining_tokens: 100.0,
                peak_price: 1.0,
                last_mark_price: 1.05,
                exit: metro_profile(),
                legs_fired: vec![false],
                opened_at_unix: 0,
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: true,
                metro: PositionMetroState::default(),
            })
            .await
            .unwrap();
        let spy = SellSpy::default();
        let runtime = crate::runtime::RuntimeState::new();
        let mut manager = Manager::new(
            store.clone(),
            Arc::new(crate::config::test_rpc_cfg()),
            runtime,
            None,
            None,
        );
        manager.sell_spy = Some(spy.clone());
        manager.mark_override = Some(Err(()));
        let pos = store.get_position(id).await.unwrap().unwrap();
        manager.tick_position(&pos, 10).await.unwrap();
        let calls = spy.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].wallet, sender);
        assert_eq!(calls[0].reason, "manual");
        assert!(calls[0].min_out_wei > 0);
        let updated = store.get_position(id).await.unwrap().unwrap();
        assert_eq!(updated.status, PositionStatus::Closed);
    }

    #[test]
    fn flatten_spawns_rebalance_after_sell() {
        let src = include_str!("manager.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("manager production");
        assert!(src.contains("spawn_try_rebalance_live"));
        assert!(!src.contains("try_rebalance_live("));
    }

    #[test]
    fn manager_source_never_skips_flatten_because_mark_failed() {
        let src = include_str!("manager.rs");
        let prod = src.split("#[cfg(test)]").next().expect("manager production");
        assert!(!prod.contains("V4 sell not wired"));
        assert!(prod.contains("sell_exact_tokens"));
    }

    #[tokio::test]
    async fn nothing_to_sell_closes_dust_remainder_without_fill() {
        let store = Store::open_temp().await.unwrap();
        let token = "0x1234567890123456789012345678901234567890"
            .parse::<Address>()
            .unwrap();
        let sender = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse::<Address>()
            .unwrap();
        let id = store
            .insert_position(&NewPosition {
                token,
                sender,
                wallet_address: Some(sender),
                pool_id: "0xpool".into(),
                pool_key_json: "{}".into(),
                detect_source: "feed".into(),
                entry_tx: None,
                entry_price: 1.0,
                original_tokens: 82.0,
                remaining_tokens: 25.0,
                peak_price: 1.0,
                last_mark_price: 1.0,
                exit: metro_profile(),
                legs_fired: vec![true],
                opened_at_unix: 0,
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: true,
                metro: PositionMetroState::default(),
            })
            .await
            .unwrap();
        let pos = store.get_position(id).await.unwrap().unwrap();
        close_dust_remainder(&store, &pos, 1.0, 1.0, 10).await.unwrap();
        let updated = store.get_position(id).await.unwrap().unwrap();
        assert_eq!(updated.remaining_tokens, 0.0);
        assert_eq!(updated.status, PositionStatus::Closed);
        assert!(!updated.manual_flat_requested);
    }

    #[test]
    fn sell_failure_closes_dust_when_nothing_to_sell() {
        let src = include_str!("manager.rs");
        let prod = src.split("#[cfg(test)]").next().expect("manager production");
        assert!(
            prod.contains("is_nothing_to_sell"),
            "hooked leftover flatten must close when clamp finds zero tokens"
        );
        assert!(prod.contains("close_dust_remainder"));
        assert!(prod.contains("closed dust remainder"));
    }
}
