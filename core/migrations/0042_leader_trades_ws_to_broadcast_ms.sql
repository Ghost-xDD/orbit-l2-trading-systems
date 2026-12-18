-- Timestamp from feed WS arrival to buy broadcast (not inclusion).
-- Populated on fast-path entries; NULL on receipt-based entries.
ALTER TABLE leader_trades ADD COLUMN ws_to_broadcast_ms BIGINT;
