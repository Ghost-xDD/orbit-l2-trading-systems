-- B2 (2026-07-26 copytrade-paper-to-live plan): route a copytrade signal
-- through the same confirm/approve flow the scanner path already uses,
-- instead of `copy_enter` refusing outright in `confirm` mode. `leader`/
-- `pool_address`/`weth_is_token0` are NULL for a scanner-sourced proposal
-- (unchanged `propose_entry` callers) and set together for a
-- copytrade-sourced one — `approve_entry` branches on `leader IS NOT NULL`
-- to decide whether to call `execution::live_enter` (scanner) or
-- `execution::copy_live_enter` (copytrade, B1) at approval time.
ALTER TABLE pending_entries
    ADD COLUMN leader TEXT,
    ADD COLUMN pool_address TEXT,
    ADD COLUMN weth_is_token0 BOOLEAN;

-- Mirrors `ws_to_position_ms`'s `position_id` linkage (migration `0015`),
-- but for the confirm-mode case where a leader buy resulted in a *proposal*
-- parked for a human decision, not (yet, or ever) an open position.
ALTER TABLE leader_trades
    ADD COLUMN pending_entry_id BIGINT;
