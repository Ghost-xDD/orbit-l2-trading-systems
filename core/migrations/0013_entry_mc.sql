-- Entry-MC gate (docs/EDGE-ANALYSIS.md §13). `<5k`-MC entries were found to be
-- a large, statistically strong net-negative bucket (rug-density risk, not a
-- "too early" timing problem) — this adds the plumbing to gate on it AND to
-- record it going forward, so future validation of this finding doesn't need
-- the after-the-fact `total_supply` backfill dance §13 needed.
--
-- `launches.total_supply` is a static ERC-20 property (assumes 18 decimals,
-- same assumption already used everywhere else in this codebase — see
-- `chain::weth_price_from_sqrt_price_x96`'s doc comment) — fetched once via
-- `chain::token_total_supply` right after a launch passes the gate, never
-- re-fetched. NULL for pre-migration launches and any launch where the RPC
-- read failed (best-effort, does not block the pipeline).
--
-- `positions.entry_mc_weth` mirrors the `entry_score`/`entry_funding_sources`
-- pattern from migration 0007: captured at entry decision time
-- (`entry_price_weth * launches.total_supply`), nullable for manual entries
-- and any position opened before this migration.
ALTER TABLE launches ADD COLUMN total_supply NUMERIC;
ALTER TABLE positions ADD COLUMN entry_mc_weth NUMERIC;

-- Carry the same value through confirm-mode's park-for-approval path (migration
-- 0009) so an approved proposal's resulting position keeps its MC instead of
-- losing it between proposal and approval (mirrors `score`/`funding_sources`).
ALTER TABLE pending_entries ADD COLUMN mc_weth NUMERIC;
