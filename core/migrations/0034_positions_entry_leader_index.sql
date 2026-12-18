-- Dashboard redesign P1 (2026-07-26 plan, "Backend work this implies"):
-- the leader scoreboard's per-leader aggregate query filters/joins
-- `positions` on `entry_leader` for every enabled leader on every page
-- load. `positions` has no index on this column today (only `leaders` and
-- `leader_trades` do) — cheap and safe to add now before that query exists,
-- per the plan's explicit callout.
CREATE INDEX IF NOT EXISTS idx_positions_entry_leader ON positions(entry_leader)
    WHERE entry_leader IS NOT NULL;
