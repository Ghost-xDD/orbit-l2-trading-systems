use crate::backfill::display_rpc_error;
use crate::detect::PoolKey;
use crate::entry::TradeContext;
use crate::exec::{sell_exact_tokens, ExecAttempt, ExecError, ExecFill, V3Route};
use crate::position::{decide_exit, ExitAction, ExitReason, PositionMarks};
use crate::store::{FillSide, NewFill, PendingExit, PositionStatus, PositionUpdate};
use crate::types::Venue;
use alloy::primitives::{Address, B256, U256};
use alloy::providers::Provider;
use alloy::sol;
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use std::future::Future;
use std::time::{Duration, Instant};

const MANAGER_TICK: Duration = Duration::from_millis(300);
const STUCK_EXIT_AFTER: Duration = Duration::from_secs(30);
const POSITION_EPSILON: f64 = 1e-12;
const WEI_PER_ETH: f64 = 1e18;

sol! {
    #[sol(rpc)]
    contract IERC20Balance {
        function balanceOf(address account) external view returns (uint256);
    }
}

pub async fn spawn_manager(position_id: i64, ctx: TradeContext) {
    tokio::spawn(async move {
        if let Err(error) = run_manager(position_id, ctx).await {
            tracing::warn!(position_id, ?error, "position manager stopped");
        }
    });
}

pub async fn recover_open_positions(ctx: TradeContext) -> Result<()> {
    for position in ctx.store.list_open_positions().await? {
        spawn_manager(position.id, ctx.clone()).await;
    }
    Ok(())
}

async fn run_manager(position_id: i64, ctx: TradeContext) -> Result<()> {
    let mut first_sell_failure_at = None;

    loop {
        let Some(position) = ctx.store.get_position(position_id).await? else {
            return Ok(());
        };
        if position.status == PositionStatus::Closed {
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
            return Ok(());
        }
        if let Some(pending) = position.pending_exit.as_ref() {
            match reconcile_pending_exit(&ctx, &position, pending).await? {
                PendingReconciliation::Waiting => {
                    tokio::time::sleep(MANAGER_TICK).await;
                    continue;
                }
                PendingReconciliation::Retry { nonce_consumed } => {
                    ctx.store.clear_pending_exit(position.id).await?;
                    recover_exit_nonce(&ctx, pending, nonce_consumed);
                    tokio::time::sleep(MANAGER_TICK).await;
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
                    recover_exit_nonce(&ctx, pending, true);
                    if closed {
                        return Ok(());
                    }
                    tokio::time::sleep(MANAGER_TICK).await;
                    continue;
                }
            }
        }

        let v3_route = if position.venue == Venue::PonsV1 {
            let mut route: V3Route =
                serde_json::from_str(&position.pool_key_json).context("parse V3 position route")?;
            if route.pool.is_zero() {
                match crate::exec::resolve_pool(
                    ctx.cfg.as_ref(),
                    ctx.wallet.as_ref(),
                    position.token,
                    route.fee,
                )
                .await
                {
                    Ok(resolved) => route = resolved,
                    Err(error) => {
                        tracing::warn!(position_id, ?error, "resolve pool for mark failed");
                        tokio::time::sleep(MANAGER_TICK).await;
                        continue;
                    }
                }
            }
            Some(route)
        } else {
            None
        };
        let v4_pool_key = if position.venue == Venue::Instant {
            Some(
                serde_json::from_str::<PoolKey>(&position.pool_key_json)
                    .context("parse V4 position pool key")?,
            )
        } else {
            None
        };
        let mark_price = if let Some(route) = v3_route.as_ref() {
            match crate::exec::v3::read_mark_price(ctx.wallet.as_ref(), route).await {
                Ok(price) => price,
                Err(_error) => {
                    tracing::debug!(position_id, "mark price read failed");
                    match mark_or_flatten_fallback(
                        Err(()),
                        position.manual_flat_requested,
                        position.last_mark_price,
                        position.entry_price,
                    ) {
                        Some(fallback) => fallback,
                        None => {
                            tokio::time::sleep(MANAGER_TICK).await;
                            continue;
                        }
                    }
                }
            }
        } else if let Some(pool_key) = v4_pool_key.as_ref() {
            match crate::exec::v4::read_mark_price(
                rpc_url(&ctx),
                ctx.cfg.pool_manager,
                pool_key,
                &position.pool_id,
            )
            .await
            {
                Ok(price) => price,
                Err(_error) => {
                    tracing::debug!(position_id, "mark price read failed");
                    match mark_or_flatten_fallback(
                        Err(()),
                        position.manual_flat_requested,
                        position.last_mark_price,
                        position.entry_price,
                    ) {
                        Some(fallback) => fallback,
                        None => {
                            tokio::time::sleep(MANAGER_TICK).await;
                            continue;
                        }
                    }
                }
            }
        } else {
            position.last_mark_price
        };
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
        let action = if position.manual_flat_requested {
            let reason = match position.manual_flat_reason.as_deref() {
                Some("fade") => ExitReason::FadeBurst,
                Some("dump") => ExitReason::DumpCluster,
                _ => ExitReason::Manual,
            };
            ExitAction::Sell {
                tokens: position.remaining_tokens,
                reason,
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
                let sell_ctx = ctx.clone();
                let sell_v3_route = v3_route.clone();
                let sell_v4_pool_key = v4_pool_key.clone();
                let intent_reason = reason.clone();
                let Some(sell_result) =
                    attempt_sell_if_clear(position.pending_exit.as_ref(), move || {
                        let sell_ctx = sell_ctx.clone();
                        let sell_v3_route = sell_v3_route.clone();
                        let sell_v4_pool_key = sell_v4_pool_key.clone();
                        let intent_store = sell_ctx.store.clone();
                        let hash_store = sell_ctx.store.clone();
                        let intent_reason = intent_reason.clone();
                        async move {
                            match position.venue {
                                Venue::PonsV1 => {
                                    let route = sell_v3_route.as_ref().ok_or_else(|| {
                                        ExecError::pre_broadcast(
                                            "missing V3 route for Pons v1 position",
                                        )
                                    })?;
                                    sell_exact_tokens(
                                        sell_ctx.cfg.as_ref(),
                                        sell_ctx.wallet.as_ref(),
                                        sell_ctx.nonce.as_ref(),
                                        &sell_ctx.send_lock,
                                        &sell_ctx.runtime,
                                        route,
                                        eth_to_wei(tokens).map_err(|error| {
                                            ExecError::pre_broadcast(error.to_string())
                                        })?,
                                        crate::exec::v3::min_out_wei(
                                            tokens * position.last_mark_price.max(position.entry_price),
                                            0.5,
                                        ),
                                        gas_gwei,
                                        true,
                                        move |attempt| {
                                            let pending = pending_exit_from_attempt(
                                                &attempt,
                                                tokens,
                                                &intent_reason,
                                            );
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
                                Venue::Instant => {
                                    let pool_key = sell_v4_pool_key.as_ref().ok_or_else(|| {
                                        ExecError::pre_broadcast(
                                            "missing V4 pool key for Instant position",
                                        )
                                    })?;
                                    crate::exec::v4::sell_exact_tokens(
                                        sell_ctx.cfg.as_ref(),
                                        sell_ctx.wallet.as_ref(),
                                        sell_ctx.nonce.as_ref(),
                                        &sell_ctx.send_lock,
                                        &sell_ctx.runtime,
                                        pool_key,
                                        eth_to_wei(tokens).map_err(|error| {
                                            ExecError::pre_broadcast(error.to_string())
                                        })?,
                                        crate::exec::v3::min_out_wei(
                                            tokens * position.last_mark_price.max(position.entry_price),
                                            0.5,
                                        ),
                                        gas_gwei,
                                        true,
                                        move |attempt| {
                                            let pending = pending_exit_from_attempt(
                                                &attempt,
                                                tokens,
                                                &intent_reason,
                                            );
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
                                Venue::PonsV2 => Ok(ExecFill {
                                    tokens: 0.0,
                                    eth: 0.0,
                                    tx_hash: B256::ZERO,
                                    price: 0.0,
                                    attempt: None,
                                    block_number: None,
                                    latency: None,
                                }),
                            }
                        }
                    })
                    .await
                else {
                    tokio::time::sleep(MANAGER_TICK).await;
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
                        recover_exit_nonce(&ctx, &pending, true);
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
                                    error = %display_rpc_error(&error),
                                    "sell outcome ambiguous; persisted pending exit for reconciliation"
                                );
                            } else {
                                tracing::warn!(
                                    position_id,
                                    token = %position.token,
                                    sender = %position.sender,
                                    error = %display_rpc_error(&error),
                                    "sell blocked before this position attempted a broadcast"
                                );
                            }
                            tokio::time::sleep(MANAGER_TICK).await;
                            continue;
                        }
                        let first_failure = first_sell_failure_at.get_or_insert_with(Instant::now);
                        if first_failure.elapsed() >= STUCK_EXIT_AFTER {
                            tracing::error!(
                                position_id,
                                token = %position.token,
                                sender = %position.sender,
                                error = %display_rpc_error(&error),
                                "stuck_exit"
                            );
                        } else {
                            tracing::warn!(
                                position_id,
                                token = %position.token,
                                sender = %position.sender,
                                error = %display_rpc_error(&error),
                                "sell attempt failed"
                            );
                        }
                    }
                }
            }
        }

        tokio::time::sleep(MANAGER_TICK).await;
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
    ctx: &TradeContext,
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
    let provider = ctx.wallet.exec_provider()?;
    let Some(receipt) = provider.get_transaction_receipt(tx_hash).await? else {
        if provider.get_transaction_by_hash(tx_hash).await?.is_some() {
            return Ok(PendingReconciliation::Waiting);
        }
        let chain_pending = provider
            .get_transaction_count(ctx.wallet.address)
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
    let weth_before = pending
        .weth_balance_before_wei
        .parse::<U256>()
        .unwrap_or(U256::ZERO);
    let (token_after, native_after, weth_after, confirmed) = match position.venue {
        Venue::PonsV1 => {
            let token_after = IERC20Balance::new(position.token, &provider)
                .balanceOf(ctx.wallet.address)
                .call()
                .await?
                ._0;
            let native_after = provider.get_balance(ctx.wallet.address).await?;
            let weth_after = IERC20Balance::new(ctx.cfg.weth, &provider)
                .balanceOf(ctx.wallet.address)
                .call()
                .await?
                ._0;
            let confirmed = crate::exec::v3::proceeds_look_confirmed(
                token_before,
                token_after,
                native_before,
                native_after,
                weth_before,
                weth_after,
            );
            (token_after, native_after, weth_after, confirmed)
        }
        Venue::Instant => {
            let token_after = IERC20Balance::new(position.token, &provider)
                .balanceOf(ctx.cfg.swapper_v4)
                .call()
                .await?
                ._0;
            let native_after = provider.get_balance(ctx.cfg.swapper_v4).await?;
            let confirmed = token_after < token_before && native_after > native_before;
            (token_after, native_after, U256::ZERO, confirmed)
        }
        Venue::PonsV2 => (token_before, native_before, weth_before, false),
    };
    if !confirmed {
        tracing::error!(
            position_id = position.id,
            %tx_hash,
            token_before = %token_before,
            token_after = %token_after,
            native_before = %native_before,
            native_after = %native_after,
            weth_before = %weth_before,
            weth_after = %weth_after,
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
    let eth_wei = if native_after > native_before {
        native_after - native_before
    } else {
        weth_after.saturating_sub(weth_before)
    };
    let tokens = wei_u256_to_eth(sold_wei);
    let eth = wei_u256_to_eth(eth_wei);
    Ok(PendingReconciliation::Filled {
        fill: ExecFill {
            tokens,
            eth,
            tx_hash,
            price: if tokens > 0.0 { eth / tokens } else { 0.0 },
            attempt: None,
            block_number: None,
            latency: None,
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
        weth_balance_before_wei: attempt.weth_balance_before_wei.to_string(),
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
        weth_balance_before_wei: attempt.weth_balance_before_wei.to_string(),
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
        weth_balance_before_wei: attempt.weth_balance_before_wei.to_string(),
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
                block_number: None,
                latency: None,
            }))
        }
        _ => anyhow::bail!("confirmed pending exit has incomplete fill snapshot"),
    }
}

fn recover_exit_nonce(ctx: &TradeContext, pending: &PendingExit, nonce_consumed: bool) {
    let Some(pending_nonce) = pending.nonce else {
        return;
    };
    let pending_hash = pending
        .tx_hash
        .as_deref()
        .and_then(|value| value.parse::<B256>().ok());
    let matches_pending = ctx.nonce.stuck().is_some_and(|stuck| {
        stuck.nonce == pending_nonce && stuck.tx_hash == pending_hash && stuck.exit_reconciliation
    });
    if !matches_pending {
        return;
    }
    if nonce_consumed {
        ctx.nonce.recover_at(pending_nonce.saturating_add(1));
    } else {
        ctx.nonce.replace_stuck();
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
    let remaining_tokens = (position.remaining_tokens - sold_tokens).max(0.0);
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
        .hoppers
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
    reason.label()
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
        "fade" => Ok(ExitReason::FadeBurst),
        "dump" => Ok(ExitReason::DumpCluster),
        other => anyhow::bail!("unknown pending exit reason: {other}"),
    }
}

fn eth_to_wei(eth: f64) -> Result<u128> {
    ensure!(eth.is_finite(), "amount must be finite");
    ensure!(eth >= 0.0, "amount must be non-negative");
    Ok((eth * WEI_PER_ETH).round() as u128)
}

fn wei_u256_to_eth(wei: U256) -> f64 {
    wei.to_string().parse::<f64>().unwrap_or(0.0) / WEI_PER_ETH
}

fn mark_or_flatten_fallback(
    mark: Result<f64, ()>,
    manual_flat_requested: bool,
    last_mark_price: f64,
    entry_price: f64,
) -> Option<f64> {
    match mark {
        Ok(price) => Some(price),
        Err(()) if manual_flat_requested => Some(last_mark_price.max(entry_price)),
        Err(()) => None,
    }
}

fn rpc_url(ctx: &TradeContext) -> &str {
    let public = ctx.cfg.public_rpc.trim();
    if !public.is_empty() {
        return public;
    }
    let exec = ctx.cfg.alchemy_exec.trim();
    if !exec.is_empty() {
        return exec;
    }
    ctx.wallet.rpc_url()
}

fn today_utc() -> String {
    Utc::now().date_naive().format("%F").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{ExecAttempt, ExecError, ExecFill};
    use crate::store::PendingExit;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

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
            weth_balance_before_wei: "0".to_owned(),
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
    fn blocked_nonce_from_another_exit_does_not_create_pending_exit() {
        let own_hash = B256::from([4; 32]);
        let own_attempt = ExecAttempt {
            nonce: 8,
            token: Address::from([5; 20]),
            requested_tokens_wei: U256::from(5),
            token_balance_before_wei: U256::from(10),
            native_balance_before_wei: U256::from(2),
            weth_balance_before_wei: U256::ZERO,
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
            weth_balance_before_wei: "0".to_owned(),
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
            weth_balance_before_wei: U256::ZERO,
        };

        let pending = pending_exit_from_attempt(&attempt, 5.0, &ExitReason::TpLeg(1));

        assert_eq!(pending.tx_hash, None);
        assert_eq!(pending.nonce, Some(11));
        assert_eq!(pending.requested_tokens, 5.0);
        assert_eq!(pending.token_balance_before_wei, "10");
        assert_eq!(pending.native_balance_before_wei, "20");
        assert_eq!(pending.weth_balance_before_wei, "0");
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
    fn flatten_uses_last_mark_when_slot0_fails() {
        assert_eq!(
            mark_or_flatten_fallback(Err(()), true, 0.02, 0.01),
            Some(0.02)
        );
        assert_eq!(mark_or_flatten_fallback(Err(()), false, 0.02, 0.01), None);
        assert_eq!(
            mark_or_flatten_fallback(Ok(0.03), true, 0.02, 0.01),
            Some(0.03)
        );
    }
}
