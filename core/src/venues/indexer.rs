//! Supervised Uniswap V4 `Initialize` indexer (2026-07-26 plan, Phase 1's
//! deferred item / parent plan §2 "standalone supervised venue indexer").
//!
//! Warms `v4_pools` with every pool's `PoolKey` as soon as it's
//! initialized — BEFORE anyone trades it — so `resolve::resolve_route`'s
//! on-demand lookup (plan §4.1 tier 3, `pool_key::fetch_pool_key`) is
//! normally a warm `Store::get_v4_pool` hit instead of a live `eth_getLogs`
//! on the copytrade hot path. Without this, PoolKey resolution still works
//! (that's what Phase 1 shipped), it's just slower on a pool's very first
//! observed trade.
//!
//! Scoped to V4 `Initialize` only. The parent plan's item #2 also wants V2
//! `PairCreated`/V3 `PoolCreated` indexing; deliberately out of scope here
//! — V3 already has its own detection path via `detector`, and V2 has no
//! execution adapter to make pre-warming worthwhile yet. The
//! `venue_indexer_cursor` table (migration `0022`) is still keyed by venue
//! rather than hardcoded to V4, so extending this later doesn't need a
//! schema change.
//!
//! Reconnect-safe: persists a block cursor after every processed chunk/log
//! and always backfills `eth_getLogs(fromBlock = cursor + 1)` before
//! resuming the live subscription — closing exactly the gap
//! `chain::ingestion::stream_logs`'s doc comment calls out as a known
//! limitation of plain `eth_subscribe` reconnects. First-ever boot (no
//! cursor row) does NOT backfill full chain history — that's an unbounded,
//! expensive `eth_getLogs` scan for a pre-warm that's a pure performance
//! optimization, not a correctness requirement (on-demand resolution
//! covers old pools fine). It seeds the cursor at the current head instead
//! and starts warming pools created from that point on.

use crate::config::Config;
use crate::store::Store;
use crate::supervise::Heartbeat;
use crate::venues::pool_key::{decode_initialize_log, parse_pool_manager, INITIALIZE_TOPIC0};
use alloy::primitives::Address;
use alloy::providers::{Provider, ProviderBuilder};
use alloy::rpc::types::{Filter, Log};
use anyhow::Result;
use futures_util::StreamExt;
use std::time::Duration;

const VENUE: &str = "v4";
/// Chunk width for backfill `eth_getLogs` calls — this chain's RPC was
/// observed (Phase 0 research) to reject overly wide log-range queries, so
/// stay comfortably under whatever cap it enforces rather than assume a
/// specific number and let a wide gap after a long outage fail outright.
const BACKFILL_CHUNK_BLOCKS: u64 = 5_000;
const RECONNECT_BACKOFF: Duration = Duration::from_millis(500);
/// Idle tick when unconfigured — just needs to be well under whatever
/// staleness threshold `main.rs` wires this task's heartbeat with.
const IDLE_TICK: Duration = Duration::from_secs(30);

/// Supervised task entry point (see `main.rs`'s `spawn_supervised` wiring,
/// mirroring `copytrade::watcher::run` and `outcomes::run_tracker`).
pub async fn run(cfg: Config, store: Store, heartbeat: Heartbeat) {
    let Some(pool_manager) = parse_pool_manager(&cfg) else {
        tracing::warn!(
            "v4_pool_indexer: V4_POOL_MANAGER not configured; idling (PoolKeys will only resolve on-demand, per Phase 1)"
        );
        loop {
            heartbeat.beat();
            tokio::time::sleep(IDLE_TICK).await;
        }
    };
    let rpc = crate::execution::pick_rpc(&cfg);

    loop {
        if let Err(e) = backfill(&rpc, &store, pool_manager, &heartbeat).await {
            tracing::warn!(
                ?e,
                "v4_pool_indexer: backfill failed; proceeding to live subscription anyway"
            );
        }
        if let Err(e) = subscribe_and_index(&cfg.alchemy_ws, &store, pool_manager, &heartbeat).await
        {
            tracing::warn!(?e, "v4_pool_indexer: live subscription ended; reconnecting");
        }
        tokio::time::sleep(RECONNECT_BACKOFF).await;
    }
}

/// Closes the gap between the last-persisted cursor and current head via
/// chunked `eth_getLogs`, persisting the cursor after each chunk so a crash
/// mid-backfill resumes rather than re-scanning from the original cursor.
async fn backfill(
    rpc: &str,
    store: &Store,
    pool_manager: Address,
    heartbeat: &Heartbeat,
) -> Result<()> {
    let provider = ProviderBuilder::new().on_http(rpc.parse()?);
    let latest = provider.get_block_number().await?;
    let cursor = store.get_indexer_cursor(VENUE).await?;
    let from = match cursor {
        Some(c) => (c as u64).saturating_add(1),
        None => {
            // First-ever boot: seed at head, no historical scan (see module doc).
            store.set_indexer_cursor(VENUE, latest as i64).await?;
            tracing::info!(
                latest,
                "v4_pool_indexer: first boot, seeding cursor at head (no historical backfill)"
            );
            return Ok(());
        }
    };
    if from > latest {
        return Ok(());
    }
    tracing::info!(
        from,
        latest,
        "v4_pool_indexer: backfilling Initialize logs after reconnect/restart gap"
    );
    let mut chunk_start = from;
    while chunk_start <= latest {
        let chunk_end = chunk_start
            .saturating_add(BACKFILL_CHUNK_BLOCKS - 1)
            .min(latest);
        let filter = Filter::new()
            .address(pool_manager)
            .event_signature(INITIALIZE_TOPIC0)
            .from_block(chunk_start)
            .to_block(chunk_end);
        let logs = provider.get_logs(&filter).await?;
        for log in &logs {
            index_log(store, log).await;
        }
        store.set_indexer_cursor(VENUE, chunk_end as i64).await?;
        heartbeat.beat();
        chunk_start = chunk_end + 1;
    }
    Ok(())
}

/// Live `Initialize` subscription. Returns (rather than looping forever) on
/// stream end/connect failure so the caller's outer loop re-backfills
/// before resubscribing, exactly like `chain::ingestion::stream_logs`'s
/// reconnect pattern but with the gap-closing backfill this module adds.
async fn subscribe_and_index(
    ws_url: &str,
    store: &Store,
    pool_manager: Address,
    heartbeat: &Heartbeat,
) -> Result<()> {
    let provider = crate::chain::ws_provider(ws_url).await?;
    let filter = Filter::new()
        .address(pool_manager)
        .event_signature(INITIALIZE_TOPIC0);
    let sub = provider.subscribe_logs(&filter).await?;
    let mut stream = sub.into_stream();
    while let Some(log) = stream.next().await {
        index_log(store, &log).await;
        if let Some(bn) = log.block_number {
            if let Err(e) = store.set_indexer_cursor(VENUE, bn as i64).await {
                tracing::warn!(?e, "v4_pool_indexer: failed to persist cursor (non-fatal, may re-index a few logs on reconnect)");
            }
        }
        heartbeat.beat();
    }
    tracing::warn!("v4_pool_indexer: live log stream ended");
    Ok(())
}

/// Decodes, re-verifies (never trust a log's data over the invariant, same
/// posture as `resolve::resolve_v4_pool_key`), and persists one
/// `Initialize` log. Silently skips anything that fails to decode/verify —
/// this is a best-effort pre-warm, not the correctness path.
async fn index_log(store: &Store, log: &Log) {
    let Some((pool_id, key)) = decode_initialize_log(log) else {
        return;
    };
    if !key.verify(pool_id) {
        tracing::warn!(pool_id = %pool_id, "v4_pool_indexer: decoded PoolKey failed PoolId verification; discarding");
        return;
    }
    let block_number = log.block_number.unwrap_or_default();
    if let Err(e) = store
        .upsert_v4_pool(&format!("{pool_id:#x}"), &key, block_number)
        .await
    {
        tracing::warn!(pool_id = %pool_id, ?e, "v4_pool_indexer: failed to persist PoolKey (non-fatal; will retry on next trade via on-demand resolution)");
    } else {
        tracing::debug!(pool_id = %pool_id, block_number, "v4_pool_indexer: warmed PoolKey");
    }
}
