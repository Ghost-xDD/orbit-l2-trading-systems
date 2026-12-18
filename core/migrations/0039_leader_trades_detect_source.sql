-- Copytrade latency: record whether the sequencer feed or Alchemy Transfer
-- logs won the race for each observed leader trade.
ALTER TABLE leader_trades
    ADD COLUMN IF NOT EXISTS detect_source TEXT;
