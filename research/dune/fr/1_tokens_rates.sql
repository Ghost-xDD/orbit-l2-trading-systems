-- FR step 1 of 4 — tier-A tokens + quote USD rates. Robinhood, 60d.
--
-- HOW TO LINK: save this query. Its URL becomes dune.com/queries/NNNNNNN.
-- In steps 2, 3, 4 replace the text  QUERY_S1  with  query_NNNNNNN
-- (lowercase "query_" + the number). That's all linking is.
--
-- Output: rows with kind='token' (tokens that became something:
-- >= $5M quote-side volume, >= 1000 traders, traded on >= 14 days)
-- and rows with kind='rate' (USD per unit of ETH / WETH / USDG).

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month
),

quotes AS (
    SELECT addr
    FROM (VALUES
        (0x5fc5360d0400a0fd4f2af552add042d716f1d168),
        (0x0bd7d308f8e1639fab988df18a8011f41eacad73),
        (0x0000000000000000000000000000000000000000)
    ) AS t(addr)
),

raw AS (
    SELECT tx_from AS wallet, block_time, block_date, amount_usd,
           token_sold_address, token_bought_address, token_sold_amount, token_bought_amount
    FROM dex.trades t
    CROSS JOIN bounds b
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
      AND t.token_sold_amount   > 0
      AND t.token_bought_amount > 0
),

prate AS (
    SELECT addr, approx_percentile(r, 0.5) AS usd_per_unit
    FROM (
        SELECT token_sold_address AS addr, amount_usd / token_sold_amount AS r
        FROM raw WHERE amount_usd > 0 AND token_sold_address IN (SELECT addr FROM quotes)
        UNION ALL
        SELECT token_bought_address AS addr, amount_usd / token_bought_amount AS r
        FROM raw WHERE amount_usd > 0 AND token_bought_address IN (SELECT addr FROM quotes)
    ) x
    GROUP BY 1
),

token_stats AS (
    SELECT token, SUM(usd) AS vol_usd, COUNT(DISTINCT wallet) AS traders,
           COUNT(DISTINCT block_date) AS n_days, MIN(block_time) AS first_ts
    FROM (
        SELECT r.wallet, r.block_time, r.block_date,
               r.token_bought_address AS token, r.token_sold_amount * p.usd_per_unit AS usd
        FROM raw r JOIN prate p ON r.token_sold_address = p.addr
        WHERE r.token_bought_address NOT IN (SELECT addr FROM quotes)
        UNION ALL
        SELECT r.wallet, r.block_time, r.block_date,
               r.token_sold_address AS token, r.token_bought_amount * p.usd_per_unit AS usd
        FROM raw r JOIN prate p ON r.token_bought_address = p.addr
        WHERE r.token_sold_address NOT IN (SELECT addr FROM quotes)
    ) x
    GROUP BY 1
)

SELECT 'token' AS kind, token AS addr, vol_usd, traders, n_days, first_ts,
       CAST(NULL AS DOUBLE) AS usd_per_unit
FROM token_stats
WHERE vol_usd >= 5000000 AND traders >= 1000 AND n_days >= 14
UNION ALL
SELECT 'rate' AS kind, addr, NULL, NULL, NULL, CAST(NULL AS TIMESTAMP), usd_per_unit
FROM prate
