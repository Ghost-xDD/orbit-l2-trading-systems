-- Per-leader copy-entry limits are intentionally durable/dashboard-editable:
-- different leaders trade different liquidity regimes.
ALTER TABLE leaders
    ADD COLUMN copy_gate_enabled BOOLEAN NOT NULL DEFAULT true,
    ADD COLUMN max_revm_price_gap_bps INT NOT NULL DEFAULT 2500,
    ADD COLUMN max_haircut_bps INT NOT NULL DEFAULT 350;

-- `latency_ms` predates phase timing and remains as the WS-to-block feed-lag
-- metric for compatibility. New rows record where reaction time was spent.
ALTER TABLE leader_trades
    ADD COLUMN tx_hash TEXT,
    ADD COLUMN gate_reason TEXT,
    ADD COLUMN ws_arrival_ms BIGINT,
    ADD COLUMN ws_to_receipt_ms BIGINT,
    ADD COLUMN ws_to_classified_ms BIGINT,
    ADD COLUMN ws_to_decision_ms BIGINT,
    ADD COLUMN ws_to_sim_ms BIGINT,
    ADD COLUMN ws_to_position_ms BIGINT,
    ADD COLUMN ws_to_mark_ms BIGINT;

CREATE INDEX idx_leader_trades_tx_hash
    ON leader_trades(tx_hash)
    WHERE tx_hash IS NOT NULL;
