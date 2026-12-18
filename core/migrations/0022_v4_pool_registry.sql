-- V4 pool registry (2026-07-26 plan, Phase 1). Separate from `venue_registry`
-- (keyed by token_address — one row per token's currently-traded route)
-- because a `PoolManager.Initialize` event warms a `PoolKey` keyed by
-- `pool_id`, V4's durable pool identity, independent of any one token
-- lookup. `venue_registry.route_json` still carries the `PoolKey` snapshot
-- for whatever route a token is currently resolved to; this table is the
-- pool-id-keyed cache that resolution reads from before falling back to an
-- `Initialize` log RPC lookup (plan §4.1 resolution order).
CREATE TABLE IF NOT EXISTS v4_pools (
    pool_id TEXT PRIMARY KEY,
    currency0 TEXT NOT NULL,
    currency1 TEXT NOT NULL,
    fee INT NOT NULL,
    tick_spacing INT NOT NULL,
    hooks TEXT NOT NULL,
    block_number BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_v4_pools_currency1 ON v4_pools(currency1);

-- Single-row-per-venue cursor for the supervised `Initialize` indexer
-- (parent plan §2) — lets a reconnect resume with an `eth_getLogs`
-- backfill instead of silently missing pools initialized while
-- disconnected (the gap `chain::ingestion::stream_logs`'s doc comment
-- calls out as a known limitation of plain `eth_subscribe`).
CREATE TABLE IF NOT EXISTS venue_indexer_cursor (
    venue TEXT PRIMARY KEY,
    last_block BIGINT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
