-- Plan 2 of the 2026-07-27 V4 live executor design: warm-state simulation
-- telemetry columns.  All nullable, no backfill, no constraint changes.
--
-- New latency stages (WS-4):
--   ws_to_plan_ms        — WS arrival → build_route_plan complete
--   plan_to_sim_ms       — plan complete → simulate_route_plan complete
--   prefetch_duration_us — time inside prefetch_plan_state
--   evm_duration_us      — time inside warm EVM (buy + sell)
--
-- Shadow sim results (WS-5):
--   plan_sim_buy_ok      — warm sim buy succeeded
--   plan_sim_sell_ok     — warm sim reverse-sell succeeded
--   plan_sim_tokens_out  — U256 as decimal string
--   plan_sim_haircut_bps — effective haircut (bps)
--   plan_sim_block       — block at which state was fetched
--   plan_sim_duration_us — total sim wall-clock time
--   plan_sim_reason      — null = success; else a sim_* slug

ALTER TABLE leader_trades
    ADD COLUMN ws_to_plan_ms        INTEGER,
    ADD COLUMN plan_to_sim_ms       INTEGER,
    ADD COLUMN prefetch_duration_us INTEGER,
    ADD COLUMN evm_duration_us      INTEGER,
    ADD COLUMN plan_sim_buy_ok      BOOLEAN,
    ADD COLUMN plan_sim_sell_ok     BOOLEAN,
    ADD COLUMN plan_sim_tokens_out  TEXT,
    ADD COLUMN plan_sim_haircut_bps INTEGER,
    ADD COLUMN plan_sim_block       BIGINT,
    ADD COLUMN plan_sim_duration_us INTEGER,
    ADD COLUMN plan_sim_reason      TEXT;
