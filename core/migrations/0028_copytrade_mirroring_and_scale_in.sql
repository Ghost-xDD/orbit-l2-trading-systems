-- B3-0/B3/B4 (2026-07-26 copytrade-paper-to-live plan):
--
-- B3-0 needs no schema change (`follow_leader` is just a new free-text
-- value for the already-untyped `leaders.exit_mode` / `positions.exit_policy`
-- columns, validated in Rust) — but B3 and B4 both do.
--
-- B3 (proportional leader-sell mirroring): the watcher needs a running
-- per-(leader, token) balance to turn a leader's partial sell into a
-- percentage of OUR position, rather than always mirroring 100%. We already
-- log every leader buy/sell as a `leader_trades` row with a WETH notional
-- (`leader_size_weth`) but never the actual token amount transferred, so
-- there is nothing to sum into a running balance. `leader_token_amount` is
-- that amount, in human units (this codebase's existing wei/1e18 convention
-- — see `copytrade::watcher::wei_to_ether`), for both buy and sell rows.
-- NULL on rows written before this migration; the running-balance query
-- naturally treats those as "no history", which fails safe to a full-exit
-- mirror (today's only behavior) rather than a wrong percentage.
ALTER TABLE leader_trades ADD COLUMN leader_token_amount DOUBLE PRECISION;

-- B4 (fresh capital vs. house money): `positions.size_weth_in` already mixes
-- leader-follow scale-in adds (new capital at risk) with TP1-continuation
-- adds (self-funded from realized profit — see `Config::tp1_add_reinvest_pct`'s
-- doc comment), so it cannot be used on its own to cap fresh capital without
-- also capping profit-funded compounding. `fresh_capital_weth` tracks only
-- the former: set to the entry size at open, incremented by
-- `Store::add_to_position`'s new `fresh` flag on a leader-follow scale-in,
-- left untouched by a TP1-continuation add. Backfill assumes every existing
-- row's entire cost basis was fresh (true for anything that predates B4,
-- since scale-in exposure checks did not exist yet to make it otherwise) —
-- a slight overcount for any row that already had a TP1 add before this
-- migration ran, which only makes the fresh-capital cap trip slightly EARLIER
-- for those rows, never later, so it stays on the safe side.
ALTER TABLE positions ADD COLUMN fresh_capital_weth DOUBLE PRECISION NOT NULL DEFAULT 0;
UPDATE positions SET fresh_capital_weth = size_weth_in;
