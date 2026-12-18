-- Persist the leader's absolute fill size (WETH spent on buys / received on
-- sells) separately from `leader_price_weth` (WETH per token). Without this
-- the dashboard only showed the microscopic per-token price, which looked
-- like we had mis-parsed a ~0.2 WETH clip as ~1e-7 WETH.
ALTER TABLE leader_trades
    ADD COLUMN IF NOT EXISTS leader_size_weth DOUBLE PRECISION;
