-- Supports the self-growing deployer blocklist (`Store::is_deployer_blocklisted`,
-- docs/EDGE-ANALYSIS.md §7), which now runs on every launch before any
-- RPC/sim spend — a fast point lookup on both sides of the join matters here.
CREATE INDEX idx_launches_deployer ON launches(deployer) WHERE deployer IS NOT NULL;
CREATE INDEX idx_positions_close_reason ON positions(close_reason) WHERE close_reason IS NOT NULL;
