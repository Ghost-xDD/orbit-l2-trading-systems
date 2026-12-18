-- Fold V4 paper positions into the shared `positions` table (Work Package
-- C0, 2026-07-26 copytrade-paper-to-live plan). One position id-space, one
-- table every exposure/PnL/reconciliation query already reads, instead of
-- V4 paper living in a second table (`v4_paper_positions`, migration
-- `0024`) that only `execution::v4_paper` knew about. Decided in the plan's
-- §9 ("V4 paper migration timing"): fold now, not deferred to V4 live —
-- keeping V4 paper split from V4 live across two tables would have been
-- the worst of both worlds.
--
-- `v4_paper_positions` was 0 rows in prod when this was written, but the
-- migration is written to correctly carry over real rows in case any exist
-- by deploy time.
--
-- V4 has no `launches` row (no `pool_address`/`weth_is_token0` — it's a
-- singleton-`PoolManager` pool keyed by `PoolId`, not a pair contract), so
-- `positions.token_address`'s FK to `launches(token_address)` needs a
-- synthetic row per migrated token first — same placeholder pattern
-- `copytrade::resolve::route_to_launch` already uses for V3's fallbacks
-- (`fee_tier = 0`, `launch_block = 0`, `deployer = NULL`).

ALTER TABLE positions ADD COLUMN pool_id TEXT;

-- Enforced going forward per the plan's explicit ask: this migration
-- cannot itself create a live row (`v4_paper_positions` was paper-only),
-- and nothing should write mode='live' + route_venue='v4' until Work
-- Package C's executor (C1-C4) actually exists — a live V4 write attempted
-- before then is exactly the "looked live and wasn't" class of bug the
-- parent plan is trying to prevent, so this is a hard DB-level reject, not
-- just a code-review convention.
ALTER TABLE positions ADD CONSTRAINT positions_no_live_v4
    CHECK (NOT (mode = 'live' AND route_venue = 'v4'));

INSERT INTO launches (token_address, pool_address, weth_is_token0, fee_tier, launch_block)
SELECT DISTINCT v.token_address, 'v4:' || v.pool_id, true, 0, 0
FROM v4_paper_positions v
ON CONFLICT (token_address) DO NOTHING;

-- New ids from `positions`' own sequence — deliberately NOT preserving
-- `v4_paper_positions.id` (446+ existing `positions` rows already spoke
-- for that id-space; see the parent plan's C0 section for why keeping two
-- id-spaces "careful forever" is worse than removing the second one now).
INSERT INTO positions (
    token_address, mode, state, entry_price_weth, size_tokens, size_weth_in,
    weth_out, peak_price_weth, ladder_stage, close_reason, opened_at, closed_at,
    entry_leader, exit_policy, route_venue, fresh_capital_weth, pool_id
)
SELECT
    v.token_address, 'paper', v.state, v.entry_price_weth, v.size_tokens, v.size_weth_in,
    v.weth_out, v.peak_price_weth, v.ladder_stage, v.close_reason, v.opened_at, v.closed_at,
    v.leader, 'ladder', 'v4', v.size_weth_in, v.pool_id
FROM v4_paper_positions v;

DROP TABLE v4_paper_positions;
