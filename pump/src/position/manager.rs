use crate::entry::TradeContext;
use crate::exec::{
    best_effort_unwrap_weth, sell_exact_tokens, ExecAttempt, ExecError, ExecFill, V3Route,
};
use crate::position::{decide_exit, ExitAction, ExitReason, PositionMarks};
use crate::store::{
    FillSide, NewFill, PendingExit, PositionRecord, PositionStatus, PositionUpdate,
};
use crate::types::ExitProfile;
use crate::wallet::{WalletGuard, WalletPool};
use alloy::primitives::{Address, B256, U256};
use alloy::providers::Provider;
use alloy::sol;
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use std::future::Future;
use std::time::{Duration, Instant};

const STUCK_EXIT_AFTER: Duration = Duration::from_secs(30);
const POSITION_EPSILON: f64 = 1e-12;
const WEI_PER_ETH: f64 = 1e18;

sol! {
    #[sol(rpc)]
    contract IERC20Balance {
        function balanceOf(address account) external view returns (uint256);
    }
}

pub async fn spawn_manager(position_id: i64, ctx: TradeContext, slot: WalletGuard) {
    tokio::spawn(async move {
        if let Err(error) = run_manager(position_id, ctx, slot).await {
            tracing::warn!(position_id, ?error, "position manager stopped");
        }
    });
}

pub async fn recover_open_positions(ctx: TradeContext) -> Result<()> {
    for position in ctx.store.list_open_positions().await? {
        let Some(slot) = recovery_slot(ctx.pool.as_ref(), &position) else {
            continue;
        };
        spawn_manager(position.id, ctx.clone(), slot).await;
    }
    Ok(())
}

pub fn manager_tick(opened_at_unix: i64, now_unix: i64, tp1_fired: bool) -> Duration {
    if tp1_fired || now_unix.saturating_sub(opened_at_unix) >= 90 {
        Duration::from_secs(1)
    } else {
        Duration::from_millis(300)
    }
}

fn sell_needs_fresh_mark(reason: &ExitReason) -> bool {
    matches!(
        reason,
        ExitReason::TpLeg(_) | ExitReason::Trail | ExitReason::HardStop
    )
}

fn flatten_action_when_mark_missing(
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

/// Time-based full exits do not need a fresh `slot0`. Same order as `decide_exit`
/// among these three: DeadOpen, then MaxHold, then Tp1Timeout.
fn time_based_full_exit(profile: &ExitProfile, marks: &PositionMarks) -> Option<ExitAction> {
    if marks.now_unix < marks.opened_at_unix {
        return None;
    }
    let held_secs = (marks.now_unix - marks.opened_at_unix) as u64;
    if let (Some(secs), Some(peak_pct)) = (profile.dead_open_secs, profile.dead_open_peak_pct) {
        let printed = marks.peak_price >= marks.entry_price * (1.0 + peak_pct / 100.0);
        if held_secs >= secs && !printed {
            return Some(ExitAction::Sell {
                tokens: marks.remaining_tokens,
                reason: ExitReason::DeadOpen,
            });
        }
    }
    if let Some(max_hold) = profile.max_hold_secs {
        if held_secs >= max_hold {
            return Some(ExitAction::Sell {
                tokens: marks.remaining_tokens,
                reason: ExitReason::MaxHold,
            });
        }
    }
    if let Some(timeout) = profile.tp1_timeout_secs {
        let tp1_fired = marks.legs_fired.first().copied().unwrap_or(false);
        if !tp1_fired && held_secs >= timeout {
            return Some(ExitAction::Sell {
                tokens: marks.remaining_tokens,
                reason: ExitReason::Tp1Timeout,
            });
        }
    }
    None
}

fn flatten_min_out_wei(tokens: f64, last_mark_price: f64, entry_price: f64) -> u128 {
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

fn markless_min_out_wei(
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

fn position_manager_tick(position: &PositionRecord) -> Duration {
    manager_tick(
        position.opened_at.timestamp(),
        Utc::now().timestamp(),
        position.legs_fired.first().copied().unwrap_or(false),
    )
}

fn recovery_slot(pool: &WalletPool, position: &PositionRecord) -> Option<WalletGuard> {
    match pool.slot_for_position_wallet(position.wallet_address) {
        Some(slot) => Some(slot),
        None => {
            if let Some(addr) = position.wallet_address {
                tracing::warn!(
                    position_id = position.id,
                    %addr,
                    "skip position recovery: wallet not in pool"
                );
            } else {
                tracing::warn!(
                    position_id = position.id,
                    "skip position recovery: wallet pool is empty"
                );
            }
            None
        }
    }
}

async fn run_manager(position_id: i64, ctx: TradeContext, slot: WalletGuard) -> Result<()> {
    let mut first_sell_failure_at = None;

    loop {
        let Some(position) = ctx.store.get_position(position_id).await? else {
            return Ok(());
        };
        if position.status == PositionStatus::Closed {
            ctx.spawn_rebalance();
            return Ok(());
        }
        if position.remaining_tokens <= POSITION_EPSILON {
            persist_position(
                &ctx,
                &position,
                0.0,
                position.peak_price,
                position.last_mark_price,
                position.legs_fired.clone(),
                PositionStatus::Closed,
                position.realized_pnl_eth,
            )
            .await?;
            ctx.store.clear_pending_exit(position.id).await?;
            ctx.spawn_rebalance();
            return Ok(());
        }
        if let Some(pending) = position.pending_exit.as_ref() {
            match reconcile_pending_exit(&ctx, &slot, &position, pending).await? {
                PendingReconciliation::Waiting => {
                    tokio::time::sleep(position_manager_tick(&position)).await;
                    continue;
                }
                PendingReconciliation::Retry { nonce_consumed } => {
                    ctx.store.clear_pending_exit(position.id).await?;
                    recover_exit_nonce(&slot, pending, nonce_consumed);
                    tokio::time::sleep(position_manager_tick(&position)).await;
                    continue;
                }
                PendingReconciliation::Filled { fill, reason } => {
                    let closed = commit_sell(
                        &ctx,
                        &position,
                        fill,
                        reason,
                        position.peak_price,
                        position.last_mark_price,
                    )
                    .await?;
                    recover_exit_nonce(&slot, pending, true);
                    after_sell_unwrap(&ctx, &slot, position.sender).await;
                    ctx.spawn_rebalance();
                    if closed {
                        return Ok(());
                    }
                    tokio::time::sleep(position_manager_tick(&position)).await;
                    continue;
                }
            }
        }

        let route: V3Route = serde_json::from_str(&position.pool_key_json)
            .context("parse position pool_key_json")?;
        let mark_price = match crate::exec::read_mark_price(&slot.wallet, &route).await {
            Ok(price) => Some(price),
            Err(error) => {
                tracing::debug!(role = "cheap", method = "slot0", position_id, ?error, "mark price read failed");
                None
            }
        };
        let mark_was_missing = mark_price.is_none();
        let mark_price =
            mark_price.unwrap_or_else(|| position.last_mark_price.max(position.entry_price));
        let next_peak = position.peak_price.max(mark_price);
        let marks = PositionMarks {
            entry_price: position.entry_price,
            mark_price,
            peak_price: next_peak,
            opened_at_unix: position.opened_at.timestamp(),
            now_unix: Utc::now().timestamp(),
            original_tokens: position.original_tokens,
            remaining_tokens: position.remaining_tokens,
            legs_fired: position.legs_fired.clone(),
        };
        let markless = mark_was_missing
            .then(|| {
                flatten_action_when_mark_missing(
                    position.manual_flat_requested,
                    &position.exit,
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
            tokio::time::sleep(position_manager_tick(&position)).await;
            continue;
        }
        let action = if let Some(action) = markless {
            action
        } else if position.manual_flat_requested {
            ExitAction::Sell {
                tokens: position.remaining_tokens,
                reason: ExitReason::Manual,
            }
        } else {
            decide_exit(&position.exit, &marks)
        };

        match action {
            ExitAction::None => {
                persist_position(
                    &ctx,
                    &position,
                    position.remaining_tokens,
                    next_peak,
                    mark_price,
                    position.legs_fired.clone(),
                    position.status,
                    position.realized_pnl_eth,
                )
                .await?;
            }
            ExitAction::Sell { tokens, reason } => {
                let gas_gwei = gas_gwei_for(&ctx, position.sender);
                let open = match ctx.store.list_open_positions().await {
                    Ok(open) => open,
                    Err(error) => {
                        tracing::warn!(position_id, ?error, "list open positions failed");
                        tokio::time::sleep(position_manager_tick(&position)).await;
                        continue;
                    }
                };
                let shares = other_open_shares_token(&position, &open);
                if reason.sweeps_wallet_balance() {
                    if shares {
                        tracing::info!(
                            position_id,
                            token = %position.token,
                            "flatten using book size; another open position shares this token"
                        );
                    } else {
                        tracing::info!(
                            position_id,
                            token = %position.token,
                            "flatten selling on-chain token balance"
                        );
                    }
                }
                let tokens_wei = requested_tokens_wei(&reason, tokens, shares)?;
                let sold_tokens = if tokens_wei == u128::MAX {
                    on_chain_token_eth(&slot, position.token).await.ok()
                } else {
                    None
                };
                let min_eth = if mark_was_missing {
                    markless_min_out_wei(
                        tokens_wei,
                        tokens,
                        sold_tokens,
                        position.last_mark_price,
                        position.entry_price,
                    )
                } else {
                    0
                };
                let sell_ctx = ctx.clone();
                let sell_slot = slot.clone();
                let sell_pool_key = route.clone();
                let intent_reason = reason.clone();
                let Some(sell_result) =
                    attempt_sell_if_clear(position.pending_exit.as_ref(), move || {
                        let sell_ctx = sell_ctx.clone();
                        let slot = sell_slot.clone();
                        let sell_pool_key = sell_pool_key.clone();
                        let intent_store = sell_ctx.store.clone();
                        let hash_store = sell_ctx.store.clone();
                        let intent_reason = intent_reason.clone();
                        async move {
                            sell_exact_tokens(
                                sell_ctx.cfg.as_ref(),
                                &slot.wallet,
                                slot.nonce.as_ref(),
                                &slot.send_lock,
                                &sell_ctx.runtime,
                                &sell_pool_key,
                                tokens_wei,
                                min_eth,
                                gas_gwei,
                                true,
                                move |attempt| {
                                    let pending =
                                        pending_exit_from_attempt(&attempt, tokens, &intent_reason);
                                    async move {
                                        intent_store
                                            .set_pending_exit(position_id, &pending)
                                            .await
                                            .map_err(|error| {
                                                ExecError::pre_broadcast(format!(
                                                    "persist pending exit intent: {error}"
                                                ))
                                            })
                                    }
                                },
                                move |tx_hash| async move {
                                    hash_store
                                        .set_pending_exit_tx_hash(position_id, tx_hash)
                                        .await
                                        .map_err(|error| {
                                            ExecError::pre_broadcast(format!(
                                                "persist pending exit transaction hash: {error}"
                                            ))
                                        })
                                },
                            )
                            .await
                        }
                    })
                    .await
                else {
                    tokio::time::sleep(position_manager_tick(&position)).await;
                    continue;
                };
                match sell_result {
                    Ok(fill) => {
                        first_sell_failure_at = None;
                        let pending = pending_exit_from_fill(&fill, tokens, &reason)?;
                        ctx.store.set_pending_exit(position.id, &pending).await?;
                        let closed =
                            commit_sell(&ctx, &position, fill, reason, next_peak, mark_price)
                                .await?;
                        recover_exit_nonce(&slot, &pending, true);
                        after_sell_unwrap(&ctx, &slot, position.sender).await;
                        ctx.spawn_rebalance();
                        if closed {
                            return Ok(());
                        }
                    }
                    Err(error) => {
                        if error.is_nothing_to_sell() {
                            persist_position(
                                &ctx,
                                &position,
                                0.0,
                                next_peak,
                                mark_price,
                                position.legs_fired.clone(),
                                PositionStatus::Closed,
                                position.realized_pnl_eth,
                            )
                            .await?;
                            ctx.store.clear_pending_exit(position.id).await?;
                            tracing::info!(
                                position_id,
                                token = %position.token,
                                "closed dust remainder; on-chain token balance is zero"
                            );
                            ctx.spawn_rebalance();
                            return Ok(());
                        }
                        if !error.is_retryable() {
                            if let Some(pending) = pending_exit_from_error(&error, tokens, &reason)
                            {
                                ctx.store.set_pending_exit(position.id, &pending).await?;
                                tracing::error!(
                                    position_id,
                                    token = %position.token,
                                    sender = %position.sender,
                                    tx_hash = ?error.tx_hash(),
                                    ?error,
                                    "sell outcome ambiguous; persisted pending exit for reconciliation"
                                );
                            } else {
                                tracing::warn!(
                                    position_id,
                                    token = %position.token,
                                    sender = %position.sender,
                                    ?error,
                                    "sell blocked before this position attempted a broadcast"
                                );
                            }
                            tokio::time::sleep(position_manager_tick(&position)).await;
                            continue;
                        }
                        let first_failure = first_sell_failure_at.get_or_insert_with(Instant::now);
                        if first_failure.elapsed() >= STUCK_EXIT_AFTER {
                            tracing::error!(
                                position_id,
                                token = %position.token,
                                sender = %position.sender,
                                ?error,
                                "stuck_exit"
                            );
                        } else {
                            tracing::warn!(
                                position_id,
                                token = %position.token,
                                sender = %position.sender,
                                ?error,
                                "sell attempt failed"
                            );
                        }
                    }
                }
            }
        }

        tokio::time::sleep(position_manager_tick(&position)).await;
    }
}

enum PendingReconciliation {
    Waiting,
    Retry { nonce_consumed: bool },
    Filled { fill: ExecFill, reason: ExitReason },
}

fn disposition_for_hashless_pending(_pending: &PendingExit) -> PendingReconciliation {
    PendingReconciliation::Retry {
        nonce_consumed: false,
    }
}

async fn reconcile_pending_exit(
    _ctx: &TradeContext,
    slot: &WalletGuard,
    position: &crate::store::PositionRecord,
    pending: &PendingExit,
) -> Result<PendingReconciliation> {
    if let Some(fill) = confirmed_fill_from_pending(pending)? {
        return Ok(PendingReconciliation::Filled {
            fill,
            reason: decode_exit_reason(&pending.reason)?,
        });
    }
    let Some(tx_hash) = pending
        .tx_hash
        .as_deref()
        .map(str::parse::<B256>)
        .transpose()
        .context("parse pending exit tx hash")?
    else {
        tracing::warn!(
            position_id = position.id,
            "pending exit has no transaction hash; treating broadcast as rejected"
        );
        return Ok(disposition_for_hashless_pending(pending));
    };
    let provider = slot.wallet.exec_provider()?;
    let Some(receipt) = provider.get_transaction_receipt(tx_hash).await? else {
        if provider.get_transaction_by_hash(tx_hash).await?.is_some() {
            return Ok(PendingReconciliation::Waiting);
        }
        let chain_pending = provider
            .get_transaction_count(slot.wallet.address)
            .pending()
            .await?;
        if pending
            .nonce
            .is_some_and(|pending_nonce| chain_pending > pending_nonce)
        {
            tracing::error!(
                position_id = position.id,
                %tx_hash,
                chain_pending,
                "pending exit hash is absent but nonce was consumed; refusing resubmission"
            );
            return Ok(PendingReconciliation::Waiting);
        }
        tracing::warn!(
            position_id = position.id,
            %tx_hash,
            "pending exit transaction absent; cleared for same-nonce replacement"
        );
        return Ok(PendingReconciliation::Retry {
            nonce_consumed: false,
        });
    };
    if !receipt.status() {
        return Ok(PendingReconciliation::Retry {
            nonce_consumed: true,
        });
    }

    let Ok(token_before) = pending.token_balance_before_wei.parse::<U256>() else {
        tracing::error!(
            position_id = position.id,
            %tx_hash,
            "confirmed pending exit lacks token balance snapshot; manual reconciliation required"
        );
        return Ok(PendingReconciliation::Waiting);
    };
    let Ok(native_before) = pending.native_balance_before_wei.parse::<U256>() else {
        tracing::error!(
            position_id = position.id,
            %tx_hash,
            "confirmed pending exit lacks native balance snapshot; manual reconciliation required"
        );
        return Ok(PendingReconciliation::Waiting);
    };
    let token_after = IERC20Balance::new(position.token, &provider)
        .balanceOf(slot.wallet.address)
        .call()
        .await?
        ._0;
    let native_after = provider.get_balance(slot.wallet.address).await?;
    if token_after >= token_before || native_after <= native_before {
        tracing::error!(
            position_id = position.id,
            %tx_hash,
            token_before = %token_before,
            token_after = %token_after,
            native_before = %native_before,
            native_after = %native_after,
            "confirmed pending exit balance deltas are inconclusive; refusing resubmission"
        );
        return Ok(PendingReconciliation::Waiting);
    }
    let sold_wei = token_before - token_after;
    let requested_wei = eth_to_wei(pending.requested_tokens)?;
    if sold_wei > U256::from(requested_wei) {
        tracing::error!(
            position_id = position.id,
            %tx_hash,
            sold_wei = %sold_wei,
            requested_wei,
            "pending exit sold more than requested; manual reconciliation required"
        );
        return Ok(PendingReconciliation::Waiting);
    }
    let eth_wei = native_after - native_before;
    let tokens = wei_u256_to_eth(sold_wei);
    let eth = wei_u256_to_eth(eth_wei);
    Ok(PendingReconciliation::Filled {
        fill: ExecFill {
            tokens,
            eth,
            tx_hash,
            price: if tokens > 0.0 { eth / tokens } else { 0.0 },
            attempt: None,
        },
        reason: decode_exit_reason(&pending.reason)?,
    })
}

fn pending_exit_from_fill(
    fill: &ExecFill,
    requested_tokens: f64,
    reason: &ExitReason,
) -> Result<PendingExit> {
    let attempt = fill
        .attempt
        .as_ref()
        .context("successful sell missing attempt snapshot")?;
    Ok(PendingExit {
        tx_hash: Some(fill.tx_hash.to_string()),
        nonce: Some(attempt.nonce),
        requested_tokens,
        token_balance_before_wei: attempt.token_balance_before_wei.to_string(),
        native_balance_before_wei: attempt.native_balance_before_wei.to_string(),
        confirmed_fill_tokens: Some(fill.tokens),
        confirmed_fill_eth: Some(fill.eth),
        reason: encode_exit_reason(reason),
        requested_at: Utc::now(),
    })
}

fn pending_exit_from_attempt(
    attempt: &ExecAttempt,
    requested_tokens: f64,
    reason: &ExitReason,
) -> PendingExit {
    PendingExit {
        tx_hash: None,
        nonce: Some(attempt.nonce),
        requested_tokens,
        token_balance_before_wei: attempt.token_balance_before_wei.to_string(),
        native_balance_before_wei: attempt.native_balance_before_wei.to_string(),
        confirmed_fill_tokens: None,
        confirmed_fill_eth: None,
        reason: encode_exit_reason(reason),
        requested_at: Utc::now(),
    }
}

fn pending_exit_from_error(
    error: &ExecError,
    requested_tokens: f64,
    reason: &ExitReason,
) -> Option<PendingExit> {
    if !error.is_own_attempt() {
        return None;
    }
    let attempt = error.attempt()?;
    Some(PendingExit {
        tx_hash: error.tx_hash().map(|hash| hash.to_string()),
        nonce: Some(attempt.nonce),
        requested_tokens,
        token_balance_before_wei: attempt.token_balance_before_wei.to_string(),
        native_balance_before_wei: attempt.native_balance_before_wei.to_string(),
        confirmed_fill_tokens: None,
        confirmed_fill_eth: None,
        reason: encode_exit_reason(reason),
        requested_at: Utc::now(),
    })
}

fn confirmed_fill_from_pending(pending: &PendingExit) -> Result<Option<ExecFill>> {
    match (pending.confirmed_fill_tokens, pending.confirmed_fill_eth) {
        (None, None) => Ok(None),
        (Some(tokens), Some(eth)) => {
            ensure!(
                tokens.is_finite() && tokens > 0.0,
                "confirmed pending exit tokens must be positive and finite"
            );
            ensure!(
                eth.is_finite() && eth >= 0.0,
                "confirmed pending exit ETH must be non-negative and finite"
            );
            let tx_hash = pending
                .tx_hash
                .as_deref()
                .context("confirmed pending exit missing transaction hash")?
                .parse::<B256>()
                .context("parse confirmed pending exit transaction hash")?;
            Ok(Some(ExecFill {
                tokens,
                eth,
                tx_hash,
                price: eth / tokens,
                attempt: None,
            }))
        }
        _ => anyhow::bail!("confirmed pending exit has incomplete fill snapshot"),
    }
}

async fn after_sell_unwrap(ctx: &TradeContext, slot: &WalletGuard, sender: Address) {
    best_effort_unwrap_weth(
        ctx.cfg.as_ref(),
        &slot.wallet,
        slot.nonce.as_ref(),
        &slot.send_lock,
        &ctx.runtime,
        gas_gwei_for(ctx, sender),
        true,
    )
    .await;
}

fn recover_exit_nonce(slot: &WalletGuard, pending: &PendingExit, nonce_consumed: bool) {
    let Some(pending_nonce) = pending.nonce else {
        return;
    };
    let pending_hash = pending
        .tx_hash
        .as_deref()
        .and_then(|value| value.parse::<B256>().ok());
    let matches_pending = slot.nonce.stuck().is_some_and(|stuck| {
        stuck.nonce == pending_nonce && stuck.tx_hash == pending_hash && stuck.exit_reconciliation
    });
    if !matches_pending {
        return;
    }
    if nonce_consumed {
        slot.nonce.recover_at(pending_nonce.saturating_add(1));
    } else {
        slot.nonce.replace_stuck();
    }
}

async fn commit_sell(
    ctx: &TradeContext,
    position: &crate::store::PositionRecord,
    fill: ExecFill,
    reason: ExitReason,
    peak_price: f64,
    mark_price: f64,
) -> Result<bool> {
    let sold_tokens = fill.tokens.min(position.remaining_tokens);
    let remaining_tokens = remaining_after_sell(&reason, position.remaining_tokens, sold_tokens);
    let legs_fired = next_legs_fired(&position.legs_fired, &reason);
    let realized_delta = fill.eth - (sold_tokens * position.entry_price);
    let realized_pnl_eth = position.realized_pnl_eth + realized_delta;
    let status = if remaining_tokens <= POSITION_EPSILON {
        PositionStatus::Closed
    } else {
        position.status
    };
    let normalized_remaining = if remaining_tokens <= POSITION_EPSILON {
        0.0
    } else {
        remaining_tokens
    };
    let is_manual = matches!(reason, ExitReason::Manual);

    if let Err(error) = ctx
        .store
        .commit_sell_fill(
            &PositionUpdate {
                id: position.id,
                remaining_tokens: normalized_remaining,
                peak_price,
                last_mark_price: mark_price,
                exit: position.exit.clone(),
                legs_fired,
                status,
                realized_pnl_eth,
                manual_flat_requested: if is_manual { Some(false) } else { None },
            },
            &NewFill {
                position_id: position.id,
                side: FillSide::Sell,
                tokens: sold_tokens,
                eth: fill.eth,
                reason: Some(exit_reason_label(&reason).to_owned()),
                tx_hash: Some(fill.tx_hash.to_string()),
                at: Utc::now(),
                day_utc: today_utc(),
                realized_pnl_eth_delta: realized_delta,
            },
        )
        .await
    {
        tracing::error!(
            ?error,
            position_id = position.id,
            tx_hash = %fill.tx_hash,
            token = %position.token,
            sender = %position.sender,
            "CRITICAL: on-chain sell succeeded but sell persistence failed"
        );
        return Err(error);
    }
    Ok(status == PositionStatus::Closed)
}

async fn attempt_sell_if_clear<S, Fut>(
    pending: Option<&PendingExit>,
    sell: S,
) -> Option<Result<ExecFill, ExecError>>
where
    S: FnOnce() -> Fut,
    Fut: Future<Output = Result<ExecFill, ExecError>>,
{
    if pending.is_some() {
        None
    } else {
        Some(sell().await)
    }
}

async fn persist_position(
    ctx: &TradeContext,
    position: &crate::store::PositionRecord,
    remaining_tokens: f64,
    peak_price: f64,
    last_mark_price: f64,
    legs_fired: Vec<bool>,
    status: PositionStatus,
    realized_pnl_eth: f64,
) -> Result<()> {
    ctx.store
        .update_position(&PositionUpdate {
            id: position.id,
            remaining_tokens: if remaining_tokens <= POSITION_EPSILON {
                0.0
            } else {
                remaining_tokens
            },
            peak_price,
            last_mark_price,
            exit: position.exit.clone(),
            legs_fired,
            status,
            realized_pnl_eth,
            manual_flat_requested: None,
        })
        .await
}

fn gas_gwei_for(ctx: &TradeContext, sender: Address) -> f64 {
    let snapshot = ctx.runtime.snapshot();
    snapshot
        .senders
        .get(&sender)
        .and_then(|cfg| cfg.gas_gwei)
        .unwrap_or(snapshot.defaults.gas_gwei)
}

fn next_legs_fired(legs_fired: &[bool], reason: &ExitReason) -> Vec<bool> {
    let mut next = legs_fired.to_vec();
    if let ExitReason::TpLeg(idx) = reason {
        if let Some(flag) = next.get_mut(*idx) {
            *flag = true;
        }
    }
    next
}

fn exit_reason_label(reason: &ExitReason) -> &'static str {
    match reason {
        ExitReason::TpLeg(_) => "tp_leg",
        ExitReason::Trail => "trail",
        ExitReason::MaxHold => "max_hold",
        ExitReason::HardStop => "hard_stop",
        ExitReason::Manual => "manual",
        ExitReason::Tp1Timeout => "tp1_timeout",
        ExitReason::DeadOpen => "dead_open",
    }
}

fn encode_exit_reason(reason: &ExitReason) -> String {
    match reason {
        ExitReason::TpLeg(index) => format!("tp_leg:{index}"),
        _ => exit_reason_label(reason).to_owned(),
    }
}

fn decode_exit_reason(value: &str) -> Result<ExitReason> {
    if let Some(index) = value.strip_prefix("tp_leg:") {
        return Ok(ExitReason::TpLeg(
            index.parse().context("parse pending tp leg index")?,
        ));
    }
    match value {
        "trail" => Ok(ExitReason::Trail),
        "max_hold" => Ok(ExitReason::MaxHold),
        "hard_stop" => Ok(ExitReason::HardStop),
        "manual" => Ok(ExitReason::Manual),
        "tp1_timeout" => Ok(ExitReason::Tp1Timeout),
        "dead_open" => Ok(ExitReason::DeadOpen),
        other => anyhow::bail!("unknown pending exit reason: {other}"),
    }
}

fn eth_to_wei(eth: f64) -> Result<u128> {
    ensure!(eth.is_finite(), "amount must be finite");
    ensure!(eth >= 0.0, "amount must be non-negative");
    Ok((eth * WEI_PER_ETH).round() as u128)
}

fn requested_tokens_wei(
    reason: &ExitReason,
    intended_tokens: f64,
    other_open_same_token: bool,
) -> Result<u128> {
    if reason.sweeps_wallet_balance() && !other_open_same_token {
        Ok(u128::MAX)
    } else {
        eth_to_wei(intended_tokens)
    }
}

fn remaining_after_sell(reason: &ExitReason, remaining: f64, sold: f64) -> f64 {
    if reason.sweeps_wallet_balance() {
        return 0.0;
    }
    let left = (remaining - sold.min(remaining)).max(0.0);
    if left <= POSITION_EPSILON {
        0.0
    } else {
        left
    }
}

fn other_open_shares_token(position: &PositionRecord, open: &[PositionRecord]) -> bool {
    let Some(wallet) = position.wallet_address else {
        return open
            .iter()
            .any(|other| other.id != position.id && other.token == position.token);
    };
    open.iter().any(|other| {
        other.id != position.id
            && other.token == position.token
            && other
                .wallet_address
                .map(|addr| addr == wallet)
                .unwrap_or(true)
    })
}

fn wei_u256_to_eth(wei: U256) -> f64 {
    wei.to_string().parse::<f64>().unwrap_or(0.0) / WEI_PER_ETH
}

async fn on_chain_token_eth(slot: &WalletGuard, token: Address) -> Result<f64> {
    let provider = slot.wallet.exec_provider()?;
    let bal = IERC20Balance::new(token, &provider)
        .balanceOf(slot.wallet.address)
        .call()
        .await?
        ._0;
    Ok(wei_u256_to_eth(bal))
}

fn today_utc() -> String {
    Utc::now().date_naive().format("%F").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{ExecAttempt, ExecError, ExecFill};
    use crate::store::PendingExit;
    use crate::types::{default_exit_profile, exit_profile_for_mode, ExitMode};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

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
        }
    }

    #[test]
    fn manager_tick_is_300ms_until_90s_or_tp1() {
        assert_eq!(
            manager_tick(1_000, 1_089, false),
            Duration::from_millis(300)
        );
        assert_eq!(manager_tick(1_000, 1_090, false), Duration::from_secs(1));
        assert_eq!(manager_tick(1_000, 1_010, true), Duration::from_secs(1));
    }

    #[test]
    fn flatten_mark_err_still_sells() {
        let early = markless_marks(10, 1.05, 1.05, 100.0, vec![false]);
        let default = default_exit_profile();
        assert!(matches!(
            flatten_action_when_mark_missing(true, &default, &early),
            Some(ExitAction::Sell {
                reason: ExitReason::Manual,
                ..
            })
        ));
        assert!(flatten_action_when_mark_missing(false, &default, &early).is_none());

        let mut hold = default_exit_profile();
        hold.max_hold_secs = Some(900);
        let hold_marks = markless_marks(901, 1.05, 1.05, 20.0, vec![true, true]);
        assert!(matches!(
            flatten_action_when_mark_missing(false, &hold, &hold_marks),
            Some(ExitAction::Sell {
                reason: ExitReason::MaxHold,
                ..
            })
        ));

        let scalp = exit_profile_for_mode(ExitMode::Scalp).unwrap();
        let timeout_marks = markless_marks(90, 1.05, 1.05, 100.0, vec![false]);
        assert!(matches!(
            flatten_action_when_mark_missing(false, &scalp, &timeout_marks),
            Some(ExitAction::Sell {
                reason: ExitReason::Tp1Timeout,
                ..
            })
        ));
        // Stale mark at TP must not keep timeout on the continue path.
        let stale_tp = markless_marks(90, 1.18, 1.18, 100.0, vec![false]);
        assert!(matches!(
            flatten_action_when_mark_missing(false, &scalp, &stale_tp),
            Some(ExitAction::Sell {
                reason: ExitReason::Tp1Timeout,
                ..
            })
        ));

        let pulse = exit_profile_for_mode(ExitMode::Pulse).unwrap();
        let dead = markless_marks(12, 1.01, 1.029, 100.0, vec![false]);
        assert!(matches!(
            flatten_action_when_mark_missing(false, &pulse, &dead),
            Some(ExitAction::Sell {
                reason: ExitReason::DeadOpen,
                ..
            })
        ));

        // TP / HardStop still need a fresh mark.
        let tp_only = markless_marks(10, 1.18, 1.18, 100.0, vec![false]);
        assert!(flatten_action_when_mark_missing(false, &scalp, &tp_only).is_none());
        let hard_only = markless_marks(10, 0.65, 1.00, 100.0, vec![false]);
        assert!(flatten_action_when_mark_missing(false, &pulse, &hard_only).is_none());

        assert!(!sell_needs_fresh_mark(&ExitReason::Manual));
        assert!(!sell_needs_fresh_mark(&ExitReason::MaxHold));
        assert!(!sell_needs_fresh_mark(&ExitReason::Tp1Timeout));
        assert!(!sell_needs_fresh_mark(&ExitReason::DeadOpen));
        assert!(sell_needs_fresh_mark(&ExitReason::TpLeg(0)));
        assert!(sell_needs_fresh_mark(&ExitReason::Trail));
        assert!(sell_needs_fresh_mark(&ExitReason::HardStop));
    }

    #[test]
    fn flatten_min_out_is_half_last_mark_or_entry() {
        assert_eq!(flatten_min_out_wei(1.0, 0.01, 0.008), 5_000_000_000_000_000);
        assert_eq!(flatten_min_out_wei(1.0, 0.008, 0.01), 5_000_000_000_000_000);
    }

    #[test]
    fn flatten_sweep_min_out_uses_sold_not_book() {
        let book = 1.0;
        let sold = 0.4;
        let mark = 0.01;
        let entry = 0.008;
        assert_eq!(
            markless_min_out_wei(u128::MAX, book, Some(sold), mark, entry),
            flatten_min_out_wei(sold, mark, entry)
        );
        assert_ne!(
            markless_min_out_wei(u128::MAX, book, Some(sold), mark, entry),
            flatten_min_out_wei(book, mark, entry)
        );
        assert_eq!(
            markless_min_out_wei(u128::MAX, book, None, mark, entry),
            0,
            "skip the markless floor on a MAX sweep when sold size is unknown"
        );
        let exact = eth_to_wei(0.3).unwrap();
        assert_eq!(
            markless_min_out_wei(exact, 0.3, Some(0.25), mark, entry),
            flatten_min_out_wei(0.3, mark, entry),
            "non-sweep sells still size the floor from book"
        );
    }

    #[test]
    fn reconcile_pending_exit_uses_exec_not_trace() {
        let src = include_str!("manager.rs");
        let body = src
            .split("async fn reconcile_pending_exit")
            .nth(1)
            .unwrap()
            .split("fn pending_exit_from_fill")
            .next()
            .unwrap();
        assert!(
            body.contains("exec_provider") || body.contains("exec_rpc_url"),
            "pending-exit reconcile must use exec, not the trace login"
        );
        assert!(
            !body.contains("rpc_url("),
            "pending-exit reconcile must not call the alchemy-first helper"
        );
        assert!(
            !body.contains("alchemy_rpc"),
            "pending-exit reconcile must not prefer ALCHEMY_RPC"
        );
        let prod = src.split("#[cfg(test)]").next().expect("manager production");
        assert!(
            !prod.contains("if !ctx.cfg.alchemy_rpc"),
            "delete the manager alchemy-first rpc_url helper"
        );
    }

    #[test]
    fn flatten_requests_full_wallet_when_this_is_the_only_open_bag() {
        assert_eq!(
            requested_tokens_wei(&ExitReason::MaxHold, 1.0, false).unwrap(),
            u128::MAX
        );
        assert_eq!(
            requested_tokens_wei(&ExitReason::HardStop, 0.3, false).unwrap(),
            u128::MAX
        );
        assert_eq!(
            requested_tokens_wei(&ExitReason::Manual, 0.3, false).unwrap(),
            u128::MAX
        );
        assert_eq!(
            requested_tokens_wei(&ExitReason::Tp1Timeout, 0.3, false).unwrap(),
            u128::MAX
        );
        assert_eq!(
            requested_tokens_wei(&ExitReason::DeadOpen, 0.3, false).unwrap(),
            u128::MAX
        );
    }

    #[test]
    fn flatten_keeps_book_size_when_another_open_position_shares_the_token() {
        assert_eq!(
            requested_tokens_wei(&ExitReason::MaxHold, 1.0, true).unwrap(),
            eth_to_wei(1.0).unwrap()
        );
    }

    #[test]
    fn tp_and_trail_never_request_full_wallet() {
        assert_eq!(
            requested_tokens_wei(&ExitReason::TpLeg(0), 0.7, false).unwrap(),
            eth_to_wei(0.7).unwrap()
        );
        assert_eq!(
            requested_tokens_wei(&ExitReason::Trail, 0.3, false).unwrap(),
            eth_to_wei(0.3).unwrap()
        );
    }

    #[test]
    fn successful_flatten_closes_even_if_fill_tokens_undershoot_book() {
        assert_eq!(
            remaining_after_sell(&ExitReason::MaxHold, 1.0, 0.999_999),
            0.0
        );
        assert_eq!(remaining_after_sell(&ExitReason::Manual, 1.0, 0.5), 0.0);
    }

    #[test]
    fn tp_sell_keeps_book_remainder() {
        let left = remaining_after_sell(&ExitReason::TpLeg(0), 1.0, 0.7);
        assert!((left - 0.3).abs() < 1e-9);
    }

    #[test]
    fn sweep_blocked_when_another_open_bag_shares_token_and_wallet() {
        let wallet = Address::from([9; 20]);
        let token = Address::from([8; 20]);
        let ours = PositionRecord {
            id: 1,
            token,
            sender: Address::from([1; 20]),
            wallet_address: Some(wallet),
            pool_id: String::new(),
            pool_key_json: String::new(),
            detect_source: crate::types::DetectSource::Feed,
            entry_tx: None,
            entry_price: 1.0,
            original_tokens: 1.0,
            remaining_tokens: 1.0,
            peak_price: 1.0,
            last_mark_price: 1.0,
            exit: crate::types::default_exit_profile(),
            legs_fired: vec![],
            opened_at: Utc::now(),
            status: PositionStatus::Open,
            realized_pnl_eth: 0.0,
            manual_flat_requested: false,
            pending_exit: None,
        };
        let mut other = ours.clone();
        other.id = 2;
        other.sender = Address::from([2; 20]);
        assert!(other_open_shares_token(
            &ours,
            &[ours.clone(), other.clone()]
        ));

        other.token = Address::from([7; 20]);
        assert!(!other_open_shares_token(
            &ours,
            &[ours.clone(), other.clone()]
        ));

        other.token = token;
        other.wallet_address = Some(Address::from([3; 20]));
        assert!(!other_open_shares_token(&ours, &[ours.clone(), other]));
    }

    #[tokio::test]
    async fn ambiguous_post_broadcast_exit_invokes_sell_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let call_counter = Arc::clone(&calls);
        let first = attempt_sell_if_clear(None, move || {
            let call_counter = Arc::clone(&call_counter);
            async move {
                call_counter.fetch_add(1, Ordering::SeqCst);
                Err::<ExecFill, ExecError>(ExecError::post_broadcast(
                    "receipt unavailable",
                    Some(B256::from([3; 32])),
                ))
            }
        })
        .await;
        assert!(first.expect("first attempt should run").is_err());

        let pending = PendingExit {
            tx_hash: Some(B256::from([3; 32]).to_string()),
            nonce: Some(7),
            requested_tokens: 5.0,
            token_balance_before_wei: "10000000000000000000".to_owned(),
            native_balance_before_wei: "1000000000000000000".to_owned(),
            confirmed_fill_tokens: None,
            confirmed_fill_eth: None,
            reason: "tp_leg:0".to_owned(),
            requested_at: Utc::now(),
        };
        let second = attempt_sell_if_clear(Some(&pending), || async {
            calls.fetch_add(1, Ordering::SeqCst);
            unreachable!("pending exit must reconcile before another sell")
        })
        .await;

        assert!(second.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn hashless_pending_retries_instead_of_waiting_forever() {
        let pending = PendingExit {
            tx_hash: None,
            nonce: Some(5),
            requested_tokens: 3.6e-12,
            token_balance_before_wei: "0".to_owned(),
            native_balance_before_wei: "1000".to_owned(),
            confirmed_fill_tokens: None,
            confirmed_fill_eth: None,
            reason: "manual".to_owned(),
            requested_at: Utc::now(),
        };
        assert!(matches!(
            disposition_for_hashless_pending(&pending),
            PendingReconciliation::Retry {
                nonce_consumed: false
            }
        ));
    }

    #[test]
    fn blocked_nonce_from_another_exit_does_not_create_pending_exit() {
        let own_hash = B256::from([4; 32]);
        let own_attempt = ExecAttempt {
            nonce: 8,
            token: Address::from([5; 20]),
            requested_tokens_wei: U256::from(5),
            token_balance_before_wei: U256::from(10),
            native_balance_before_wei: U256::from(2),
        };
        let own_error = ExecError::post_broadcast("receipt unavailable", Some(own_hash))
            .with_attempt(own_attempt);
        let blocked =
            ExecError::blocked_by_stuck_nonce("another position owns nonce_stuck", Some(own_hash));

        assert!(pending_exit_from_error(&own_error, 5.0, &ExitReason::TpLeg(0)).is_some());
        assert!(pending_exit_from_error(&blocked, 5.0, &ExitReason::TpLeg(0)).is_none());
    }

    #[test]
    fn confirmed_pending_exit_rehydrates_mined_fill_without_balance_reads() {
        let tx_hash = B256::from([6; 32]);
        let pending = PendingExit {
            tx_hash: Some(tx_hash.to_string()),
            nonce: Some(9),
            requested_tokens: 5.0,
            token_balance_before_wei: "10000000000000000000".to_owned(),
            native_balance_before_wei: "1000000000000000000".to_owned(),
            confirmed_fill_tokens: Some(5.0),
            confirmed_fill_eth: Some(2.0),
            reason: "tp_leg:0".to_owned(),
            requested_at: Utc::now(),
        };

        let fill = confirmed_fill_from_pending(&pending)
            .unwrap()
            .expect("confirmed snapshot should produce fill");

        assert_eq!(fill.tx_hash, tx_hash);
        assert_eq!(fill.tokens, 5.0);
        assert_eq!(fill.eth, 2.0);
        assert_eq!(fill.price, 0.4);
    }

    #[test]
    fn pending_exit_intent_contains_request_and_balance_snapshots() {
        let attempt = ExecAttempt {
            nonce: 11,
            token: Address::from([7; 20]),
            requested_tokens_wei: U256::from(5),
            token_balance_before_wei: U256::from(10),
            native_balance_before_wei: U256::from(20),
        };

        let pending = pending_exit_from_attempt(&attempt, 5.0, &ExitReason::TpLeg(1));

        assert_eq!(pending.tx_hash, None);
        assert_eq!(pending.nonce, Some(11));
        assert_eq!(pending.requested_tokens, 5.0);
        assert_eq!(pending.token_balance_before_wei, "10");
        assert_eq!(pending.native_balance_before_wei, "20");
        assert_eq!(pending.reason, "tp_leg:1");
        assert_eq!(pending.confirmed_fill_tokens, None);
        assert_eq!(pending.confirmed_fill_eth, None);
    }

    #[test]
    fn tp1_timeout_round_trips_pending_reason() {
        assert_eq!(exit_reason_label(&ExitReason::Tp1Timeout), "tp1_timeout");
        assert_eq!(encode_exit_reason(&ExitReason::Tp1Timeout), "tp1_timeout");
        assert!(matches!(
            decode_exit_reason("tp1_timeout").unwrap(),
            ExitReason::Tp1Timeout
        ));
    }

    #[test]
    fn dead_open_round_trips_pending_reason() {
        assert_eq!(exit_reason_label(&ExitReason::DeadOpen), "dead_open");
        assert_eq!(encode_exit_reason(&ExitReason::DeadOpen), "dead_open");
        assert!(matches!(
            decode_exit_reason("dead_open").unwrap(),
            ExitReason::DeadOpen
        ));
    }
}
