-- Cluster-mode audit trail (2026-07-31 cluster + fast-copy).
-- Every trigger / skip / scout entry / confirm / expiry is a row so silent
-- drops are impossible to miss when iterating on the strategy (spec §5.7).
-- Call sites that skip a cluster signal MUST insert with event_type='skip'
-- and a concrete skip_reason; Task 6+ wires those inserts.

CREATE TABLE cluster_events (
  id SERIAL PRIMARY KEY,
  timestamp_ms BIGINT NOT NULL,
  token TEXT NOT NULL,
  leader_wallet TEXT NOT NULL,
  leader_handle TEXT,
  tx_hash TEXT NOT NULL,
  event_type TEXT NOT NULL,
  skip_reason TEXT,
  size_eth DOUBLE PRECISION,
  venue TEXT,
  ws_to_broadcast_ms BIGINT,
  block_lag INT,
  cluster_window_id TEXT,
  created_at TIMESTAMPTZ DEFAULT NOW()
);

CREATE INDEX idx_cluster_events_token ON cluster_events(token);
CREATE INDEX idx_cluster_events_event_type ON cluster_events(event_type);
CREATE INDEX idx_cluster_events_created_at ON cluster_events(created_at DESC);
