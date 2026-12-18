-- M3 executor: record real gas cost per live order so live PnL is honest and
-- the M5 pilot sizing has actual gas numbers (docs/STATUS.md's open requirement),
-- not a paper-mode zero-gas guess. NUMERIC/WETH-denominated like the other money
-- columns; NULL for paper orders (no gas) and for pre-M3 rows.
ALTER TABLE orders ADD COLUMN gas_weth NUMERIC;
