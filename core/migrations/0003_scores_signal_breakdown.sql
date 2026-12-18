-- Persist the individual signals behind each score, not just the rolled-up
-- number + a prose sentence. Without these, any consumer that needs the raw
-- per-signal data (e.g. the Telegram bot's DB-poll fallback, see
-- terminal/bot/telegram.ts) can only get it from the live WS broadcast,
-- which is a bare tokio::broadcast with no replay — a dropped message means
-- that consumer's fallback path degrades to a bare score with no breakdown.
-- These columns keep both delivery paths at parity.
ALTER TABLE scores ADD COLUMN age_secs BIGINT;
ALTER TABLE scores ADD COLUMN buyers_per_min DOUBLE PRECISION;
ALTER TABLE scores ADD COLUMN buy_sell_ratio DOUBLE PRECISION;
ALTER TABLE scores ADD COLUMN liquidity_growing BOOLEAN;
-- false means "not measured in this phase" (see scoring::ATTAINABLE_MAX),
-- NOT "measured and found lacking" — consumers must render these two cases
-- differently or they mislead the reader into thinking something is wrong
-- with the specific token.
ALTER TABLE scores ADD COLUMN funding_resolved BOOLEAN;
ALTER TABLE scores ADD COLUMN smart_wallets_in_first_10 INT;
ALTER TABLE scores ADD COLUMN pool_supply_pct_at_gate SMALLINT;
ALTER TABLE scores ADD COLUMN haircut_bps BIGINT;
