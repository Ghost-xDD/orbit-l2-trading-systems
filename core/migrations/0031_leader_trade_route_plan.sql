-- Plan 1 of the 2026-07-27 V4 live executor design: every leader trade now
-- records whether we could reconstruct an executable route plan for it, and
-- if not, exactly why.
--
-- This is shadow telemetry, not a gate. It exists to answer the question the
-- existing `gate_reason` cannot: of the V4 trades we skip, how many are
-- skipped because the route is genuinely unsupported versus because a pool
-- key was cold at the moment we looked. Those two numbers imply completely
-- different work, and today they are one bucket.
--
-- `route_plan_json` is a serialized `venues::route_plan::RoutePlanRecord`:
-- the ordered hops (each with the pool identity the swapper would use), plus
-- schema version, chain id, leader tx, observed block, plan hash, and the
-- static hook classification per hop. `route_plan_reason` is a stable
-- `plan_*` string from `venues::route_plan::PlanRejection`, NULL when a plan
-- was built. Both NULL for rows predating this column.
ALTER TABLE leader_trades
    ADD COLUMN route_plan_json JSONB,
    ADD COLUMN route_plan_reason TEXT;

-- The coverage funnel is grouped by reason and scanned over recent rows;
-- without this it is a sequential scan of the whole table on every refresh.
CREATE INDEX IF NOT EXISTS leader_trades_route_plan_reason_idx
    ON leader_trades (route_plan_reason)
    WHERE route_plan_reason IS NOT NULL;
