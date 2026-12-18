-- dune_bsc_gate0.sql — Spellbook chain-name check (Gate 0).
--
-- dex.trades uses 'bnb' for BSC. If blockchain = 'bsc' is the only
-- name we try and the result is empty, the query is wrong, not "no
-- grinders." This compares both names on a 7-day window.

SELECT
    blockchain,
    COUNT(*) AS n
FROM dex.trades
WHERE blockchain IN ('bnb', 'bsc')
  AND block_month >= DATE_TRUNC('month', CURRENT_DATE - INTERVAL '7' DAY)
  AND block_time  >= CURRENT_TIMESTAMP - INTERVAL '7' DAY
GROUP BY 1
ORDER BY n DESC
