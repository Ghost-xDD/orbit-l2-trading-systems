-- A6 (2026-07-26 copytrade-paper-to-live plan): copytrade's edge is being
-- early, and the round-trip sim already burns ~95% of the ~600ms paper
-- entry budget (measured from prod `leader_trades`, n=233). Going live adds
-- a real sign+broadcast+receipt-wait on top of that — this column makes
-- that added cost visible per-trade instead of only inferred from worse
-- fills. `NULL` for paper entries (no tx to send) and for trades that
-- predate this column.
ALTER TABLE leader_trades
    ADD COLUMN ws_to_tx_sent_ms BIGINT;
