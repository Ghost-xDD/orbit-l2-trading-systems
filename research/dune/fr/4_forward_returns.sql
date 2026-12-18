-- FR step 4 — copyable-leader scoring. Robinhood, 60d.
-- (Step 2 is folded in here; you don't need query 8679549 any more.)
--
-- HOW TO LINK (materialized views, not query_ references):
--   1. Open query 8672944 (S1). Click "Materialize" under Run. Name it
--      e.g. fr_s1, any schedule. Dune shows the full table name like
--      dune.<yourhandle>.result_fr_s1  -> paste it over  MV_S1  below.
--   2. Open query 8679618 (S3). Materialize as fr_s3. Paste its full
--      name over  MV_S3  below.
--   3. Run this. Export CSV.
-- Why: query_NNN inlines the other query's SQL into this plan (that's
-- what blew the stage limit). A materialized view is a stored table.
--
-- WHAT IT MEASURES, per wallet, from its buys and the token's price after:
--   med_lag_cost      px(t+1m)/fill - 1     what a copier ~1 min late pays
--   ret_h / hit_h     px(t+h)/fill - 1      the leader's own entry quality
--   cret_h / chit_h   px(t+h)/px(t+1m) - 1  what the COPIER earns by h  <-- the one
--   med_excess_15     cret_15 minus crowd median on the same token
--   chit_15_recent / _older                  did the signal hold this month
--
-- Labeled rows = 16 known wallets, gates bypassed. Unlabeled = passed.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month,
        CURRENT_TIMESTAMP - INTERVAL '30' DAY AS half_cut
),

tokens AS (SELECT addr AS token FROM dune.manny_unc.result_fr_s1 WHERE kind = 'token'),
prate  AS (SELECT addr, usd_per_unit FROM dune.manny_unc.result_fr_s1 WHERE kind = 'rate'),
buys   AS (SELECT * FROM dune.manny_unc.result_fr_s3),

-- minute VWAP for tier-A tokens
raw AS (
    SELECT block_time, token_sold_address, token_bought_address, token_sold_amount, token_bought_amount
    FROM dex.trades t
    CROSS JOIN bounds b
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
      AND t.token_sold_amount   > 0
      AND t.token_bought_amount > 0
),

legs AS (
    SELECT r.token_bought_address AS token, r.block_time,
           r.token_bought_amount AS qty, r.token_sold_amount * p.usd_per_unit AS usd
    FROM raw r
    JOIN prate  p ON r.token_sold_address   = p.addr
    JOIN tokens t ON r.token_bought_address = t.token
    UNION ALL
    SELECT r.token_sold_address AS token, r.block_time,
           r.token_sold_amount AS qty, r.token_bought_amount * p.usd_per_unit AS usd
    FROM raw r
    JOIN prate  p ON r.token_bought_address = p.addr
    JOIN tokens t ON r.token_sold_address   = t.token
),

px AS (
    SELECT token, DATE_TRUNC('minute', block_time) AS minute, SUM(usd) / SUM(qty) AS vwap
    FROM legs
    WHERE usd >= 1
    GROUP BY 1, 2
),

-- first available minute price at or after t+h, within tolerance
fwd AS (
    SELECT b.wallet, b.tx_hash, h.h, MIN_BY(p.vwap, p.minute) AS px_h
    FROM buys b
    CROSS JOIN (VALUES (1, 3), (5, 5), (15, 10), (60, 30)) AS h(h, tol)
    JOIN px p
      ON p.token = b.token
     AND p.minute >= DATE_ADD('minute', h.h, b.buy_min)
     AND p.minute <= DATE_ADD('minute', h.h + h.tol, b.buy_min)
    GROUP BY 1, 2, 3
),

rets AS (
    SELECT
        b.wallet, b.label, b.tx_hash, b.token, b.block_time, b.usd,
        MAX(CASE WHEN f.h = 1  THEN f.px_h END) / b.fill_px - 1 AS ret_1,
        MAX(CASE WHEN f.h = 5  THEN f.px_h END) / b.fill_px - 1 AS ret_5,
        MAX(CASE WHEN f.h = 15 THEN f.px_h END) / b.fill_px - 1 AS ret_15,
        MAX(CASE WHEN f.h = 60 THEN f.px_h END) / b.fill_px - 1 AS ret_60,
        MAX(CASE WHEN f.h = 5  THEN f.px_h END) / MAX(CASE WHEN f.h = 1 THEN f.px_h END) - 1 AS cret_5,
        MAX(CASE WHEN f.h = 15 THEN f.px_h END) / MAX(CASE WHEN f.h = 1 THEN f.px_h END) - 1 AS cret_15,
        MAX(CASE WHEN f.h = 60 THEN f.px_h END) / MAX(CASE WHEN f.h = 1 THEN f.px_h END) - 1 AS cret_60
    FROM buys b
    LEFT JOIN fwd f ON b.wallet = f.wallet AND b.tx_hash = f.tx_hash
    GROUP BY 1, 2, 3, 4, 5, 6, b.fill_px
),

tokbase AS (
    SELECT token, approx_percentile(cret_15, 0.5) AS base_cret_15
    FROM rets WHERE cret_15 IS NOT NULL
    GROUP BY 1
),

rets_x AS (
    SELECT r.*, r.cret_15 - tb.base_cret_15 AS excess_15,
           (r.block_time >= bo.half_cut) AS recent
    FROM rets r
    LEFT JOIN tokbase tb ON r.token = tb.token
    CROSS JOIN bounds bo
),

agg AS (
    SELECT
        wallet, MIN(label) AS label,
        COUNT(*) AS n_buys,
        COUNT(DISTINCT token) AS n_tokens,
        COUNT(DISTINCT DATE_TRUNC('day', block_time)) AS n_days,
        COUNT(*) * 1.0 / COUNT(DISTINCT DATE_TRUNC('day', block_time)) AS buys_per_day,
        approx_percentile(usd, 0.5) AS med_buy_usd,
        COUNT(*) FILTER (WHERE ret_1 IS NOT NULL) * 1.0 / COUNT(*) AS px_coverage,
        approx_percentile(ret_1,  0.5) AS med_lag_cost,
        COUNT(*) FILTER (WHERE ret_1 > 0.03) * 1.0 / NULLIF(COUNT(*) FILTER (WHERE ret_1 IS NOT NULL), 0) AS pct_lag_gt_3pct,
        approx_percentile(ret_5,  0.5) AS med_ret_5,
        approx_percentile(ret_15, 0.5) AS med_ret_15,
        approx_percentile(ret_60, 0.5) AS med_ret_60,
        COUNT(*) FILTER (WHERE ret_15 > 0) * 1.0 / NULLIF(COUNT(*) FILTER (WHERE ret_15 IS NOT NULL), 0) AS hit_15,
        COUNT(*) FILTER (WHERE ret_60 > 0) * 1.0 / NULLIF(COUNT(*) FILTER (WHERE ret_60 IS NOT NULL), 0) AS hit_60,
        approx_percentile(cret_5,  0.5) AS med_cret_5,
        approx_percentile(cret_15, 0.5) AS med_cret_15,
        approx_percentile(cret_60, 0.5) AS med_cret_60,
        COUNT(*) FILTER (WHERE cret_15 > 0) * 1.0 / NULLIF(COUNT(*) FILTER (WHERE cret_15 IS NOT NULL), 0) AS chit_15,
        COUNT(*) FILTER (WHERE cret_60 > 0) * 1.0 / NULLIF(COUNT(*) FILTER (WHERE cret_60 IS NOT NULL), 0) AS chit_60,
        approx_percentile(cret_15, 0.10) AS p10_cret_15,
        approx_percentile(cret_15, 0.90) AS p90_cret_15,
        approx_percentile(excess_15, 0.5) AS med_excess_15,
        COUNT(*) FILTER (WHERE excess_15 > 0) * 1.0 / NULLIF(COUNT(*) FILTER (WHERE excess_15 IS NOT NULL), 0) AS excess_hit_15,
        COUNT(*) FILTER (WHERE recent) AS n_recent,
        COUNT(*) FILTER (WHERE recent AND cret_15 > 0) * 1.0
            / NULLIF(COUNT(*) FILTER (WHERE recent AND cret_15 IS NOT NULL), 0) AS chit_15_recent,
        COUNT(*) FILTER (WHERE NOT recent AND cret_15 > 0) * 1.0
            / NULLIF(COUNT(*) FILTER (WHERE NOT recent AND cret_15 IS NOT NULL), 0) AS chit_15_older,
        MAX(block_time) AS last_buy_ts
    FROM rets_x
    GROUP BY 1
)

SELECT *
FROM (
    SELECT
        CAST(wallet AS VARCHAR) AS wallet,
        label,
        n_buys, n_tokens, n_days,
        ROUND(buys_per_day, 1) AS buys_per_day,
        ROUND(med_buy_usd, 0) AS med_buy_usd,
        ROUND(px_coverage, 3) AS px_coverage,
        ROUND(med_lag_cost, 4) AS med_lag_cost,
        ROUND(pct_lag_gt_3pct, 3) AS pct_lag_gt_3pct,
        ROUND(med_ret_5,  4) AS med_ret_5,
        ROUND(med_ret_15, 4) AS med_ret_15,
        ROUND(med_ret_60, 4) AS med_ret_60,
        ROUND(hit_15, 3) AS hit_15,
        ROUND(hit_60, 3) AS hit_60,
        ROUND(med_cret_5,  4) AS med_cret_5,
        ROUND(med_cret_15, 4) AS med_cret_15,
        ROUND(med_cret_60, 4) AS med_cret_60,
        ROUND(chit_15, 3) AS chit_15,
        ROUND(chit_60, 3) AS chit_60,
        ROUND(p10_cret_15, 4) AS p10_cret_15,
        ROUND(p90_cret_15, 4) AS p90_cret_15,
        ROUND(med_excess_15, 4) AS med_excess_15,
        ROUND(excess_hit_15, 3) AS excess_hit_15,
        n_recent,
        ROUND(chit_15_recent, 3) AS chit_15_recent,
        ROUND(chit_15_older, 3) AS chit_15_older,
        DATE_DIFF('hour', last_buy_ts, CURRENT_TIMESTAMP) AS hours_since_last_buy,
        (
            n_buys >= 30
            AND n_tokens >= 10
            AND px_coverage >= 0.8
            AND buys_per_day <= 60
            AND med_buy_usd >= 40
            AND COALESCE(med_lag_cost, 1) <= 0.02
            AND COALESCE(pct_lag_gt_3pct, 1) <= 0.20
            AND COALESCE(chit_15, 0) >= 0.55
            AND COALESCE(med_cret_15, -1) > 0
            AND COALESCE(med_excess_15, -1) > 0
            AND COALESCE(chit_15_recent, 0) >= 0.50
            AND COALESCE(chit_15_older, 0) >= 0.50
            AND DATE_DIFF('hour', last_buy_ts, CURRENT_TIMESTAMP) <= 72
        ) AS pass_copyable
    FROM agg
) f
WHERE label IS NOT NULL OR pass_copyable
ORDER BY
    CASE WHEN label LIKE 'gold%' THEN 0 WHEN label LIKE 'reject%' THEN 1 ELSE 2 END,
    med_excess_15 DESC
LIMIT 2000
