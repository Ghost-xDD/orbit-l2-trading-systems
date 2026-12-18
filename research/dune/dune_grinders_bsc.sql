-- dune_grinders_bsc.sql — Gate 2 universe sketch. Do not overwrite v2.
--
-- Feature extractor, not a roster. No WR gate, no WR sort. Dollars are
-- ranked later in Python. Window 60 days on dex.trades blockchain = 'bnb'.
--
-- Quotes are Gate 1 measured, not assumed: USDT, WBNB, USDC, native 0x0
-- (symbol BNB). n_native_eee was 0; do not treat 0xeee as native.
-- 2a16 BSC med_buy was 117. The wallet-level band is 20–600 so that
-- number is a center, not the law. Hold starting rail 600–7200 s
-- (2a16 med_hold 984). pct_le_300s is emitted only: 2a16 was 0.283 and
-- a 0.25 WHERE would drop the calibration row.
--
-- No skip-from. No lane C / same-second vs 2a16 (that is copytraders).
-- Refs (gold three) are force-included even with zero rows. e90c and
-- 547dd6 had zero bnb fills in Gate 1; that is not a failed query.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month
),

refs AS (
    SELECT addr
    FROM (
        VALUES
            (0xe90c0a6c84125e82b1f8f5f3167953e73338f964),
            (0x2a16e2aaa49774d4446b1b5732872cf932396b00),
            (0x547dd6e4b0296446837d15776e1d9318ba20824f)
    ) AS t(addr)
),

quotes AS (
    SELECT addr, bucket
    FROM (
        VALUES
            (0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c, 'wbnb'),
            (0x55d398326f99059ff775485246999027b3197955, 'usdt'),
            (0x8ac76a51cc950d9822d68b83fe1ad97b32cd580d, 'usdc'),
            (0x0000000000000000000000000000000000000000, 'native')
    ) AS t(addr, bucket)
),

-- 1. Unfiltered tape. No USD predicate (finding 8).
tape AS (
    SELECT
        t.tx_from AS wallet,
        t.tx_to,
        t.tx_hash,
        t.evt_index,
        t.block_time,
        t.block_date,
        t.amount_usd,
        t.token_sold_address,
        t.token_bought_address,
        t.token_sold_amount,
        t.token_bought_amount,
        COALESCE(qs.bucket, 'other') AS sold_bucket,
        COALESCE(qb.bucket, 'other') AS bought_bucket
    FROM dex.trades t
    CROSS JOIN bounds b
    LEFT JOIN quotes qs ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb ON t.token_bought_address = qb.addr
    WHERE t.blockchain = 'bnb'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
),

-- 2. One row per leg. 'swap' is memecoin -> memecoin (routing / arb).
legs0 AS (
    SELECT
        wallet, tx_hash, evt_index, block_time, block_date, tx_to, amount_usd,
        CASE
            WHEN sold_bucket <> 'other' AND bought_bucket =  'other' THEN 'buy'
            WHEN sold_bucket =  'other' AND bought_bucket <> 'other' THEN 'sell'
            WHEN sold_bucket =  'other' AND bought_bucket =  'other' THEN 'swap'
        END AS side,
        CASE
            WHEN sold_bucket <> 'other' AND bought_bucket =  'other' THEN token_bought_address
            WHEN sold_bucket =  'other' AND bought_bucket <> 'other' THEN token_sold_address
        END AS token,
        CASE
            WHEN sold_bucket <> 'other' AND bought_bucket =  'other' THEN token_bought_amount
            WHEN sold_bucket =  'other' AND bought_bucket <> 'other' THEN token_sold_amount
        END AS token_qty,
        CASE
            WHEN sold_bucket <> 'other' AND bought_bucket =  'other' THEN token_sold_amount
            WHEN sold_bucket =  'other' AND bought_bucket <> 'other' THEN token_bought_amount
        END AS quote_qty,
        CASE
            WHEN sold_bucket <> 'other' AND bought_bucket =  'other' THEN sold_bucket
            WHEN sold_bucket =  'other' AND bought_bucket <> 'other' THEN bought_bucket
        END AS quote_bucket
    FROM tape
),

txleg AS (
    SELECT
        wallet, tx_hash,
        MAX(CASE WHEN side = 'swap'           THEN 1 ELSE 0 END) AS has_swap,
        MAX(CASE WHEN side IN ('buy', 'sell') THEN 1 ELSE 0 END) AS has_quote_leg
    FROM legs0
    GROUP BY 1, 2
),

legs AS (
    SELECT
        l.*,
        (x.has_swap = 1 AND x.has_quote_leg = 1) AS is_routed
    FROM legs0 l
    JOIN txleg x ON l.wallet = x.wallet AND l.tx_hash = x.tx_hash
),

qrate AS (
    SELECT
        quote_bucket,
        approx_percentile(amount_usd / quote_qty, 0.5) AS usd_per_unit
    FROM legs
    WHERE side IN ('buy', 'sell')
      AND amount_usd > 0
      AND quote_qty  > 0
    GROUP BY 1
),

priced AS (
    SELECT
        l.wallet, l.tx_hash, l.evt_index, l.block_time, l.side, l.token,
        l.token_qty, l.quote_bucket,
        l.quote_qty * r.usd_per_unit AS quote_usd
    FROM legs l
    JOIN qrate r ON l.quote_bucket = r.quote_bucket
    WHERE l.side IN ('buy', 'sell')
      AND NOT l.is_routed
      AND l.token IS NOT NULL
      AND l.token_qty > 0
      AND l.quote_qty > 0
),

wal AS (
    SELECT
        wallet,
        COUNT(*) AS n_fills,
        COUNT(DISTINCT tx_hash)    AS n_txs,
        COUNT(DISTINCT block_date) AS days_active,
        COUNT(DISTINCT tx_to)      AS n_to,
        COUNT(DISTINCT token)      AS n_tokens,
        SUM(CASE WHEN side = 'swap' THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS swap_share,
        SUM(CASE WHEN is_routed     THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS routed_share,
        SUM(CASE WHEN side = 'buy' AND amount_usd > 0 THEN 1 ELSE 0 END) AS n_priced_buys,
        approx_percentile(
            CASE WHEN side = 'buy' AND amount_usd > 0 THEN amount_usd END, 0.5
        ) AS med_buy_usd,
        SUM(CASE WHEN quote_bucket = 'usdt'   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS usdt_share,
        SUM(CASE WHEN quote_bucket = 'wbnb'   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS wbnb_share,
        SUM(CASE WHEN quote_bucket = 'usdc'   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS usdc_share,
        SUM(CASE WHEN quote_bucket = 'native' THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS native_share,
        SUM(CASE WHEN quote_bucket IS NULL    THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS other_share,
        MAX(block_time) AS last_ts
    FROM legs
    GROUP BY 1
),

eligible AS (
    SELECT w.*
    FROM wal w
    WHERE
        w.wallet IN (SELECT addr FROM refs)
        OR (
            NOT STARTS_WITH(LOWER(CAST(w.wallet AS VARCHAR)), '0x000000')
            AND w.days_active >= 10
            AND w.n_txs >= 80
            AND w.n_txs < 12000
            AND w.n_tokens >= 10
            AND w.n_to < 80
            AND w.swap_share <= 0.50
            AND w.n_priced_buys >= 20
            AND w.med_buy_usd BETWEEN 20 AND 600
        )
),

sources AS (
    SELECT wallet FROM eligible
    UNION
    SELECT addr AS wallet FROM refs
),

slegs AS (
    SELECT p.*
    FROM priced p
    JOIN sources s ON p.wallet = s.wallet
),

lagged AS (
    SELECT
        wallet, token, side, block_time, tx_hash, evt_index,
        token_qty, quote_usd, quote_bucket,
        LAG(side) OVER (
            PARTITION BY wallet, token ORDER BY block_time, tx_hash, evt_index
        ) AS prev_side
    FROM slegs
),

numbered AS (
    SELECT
        wallet, token, side, block_time, token_qty, quote_usd, quote_bucket,
        SUM(
            CASE WHEN side = 'buy' AND COALESCE(prev_side, 'sell') = 'sell'
                 THEN 1 ELSE 0 END
        ) OVER (
            PARTITION BY wallet, token
            ORDER BY block_time, tx_hash, evt_index
            ROWS UNBOUNDED PRECEDING
        ) AS session_id
    FROM lagged
),

sessions AS (
    SELECT
        wallet, token, session_id,
        MIN(CASE WHEN side = 'buy'  THEN block_time END) AS open_ts,
        MAX(CASE WHEN side = 'sell' THEN block_time END) AS close_ts,
        SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out,
        COUNT(DISTINCT quote_bucket) AS n_quote_buckets
    FROM numbered
    WHERE session_id > 0
    GROUP BY 1, 2, 3
),

judged AS (
    SELECT
        wallet,
        qty_sold / qty_bought AS resolved_frac,
        DATE_DIFF('second', open_ts, close_ts) AS hold_s,
        n_quote_buckets,
        quote_out - quote_in AS pnl_usd,
        quote_out > quote_in * LEAST(1.0, qty_sold / qty_bought) AS is_win
    FROM sessions
    WHERE qty_bought > 0
      AND quote_in   > 0
      AND open_ts IS NOT NULL
),

sess_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_sessions,
        SUM(CASE WHEN resolved_frac >= 0.80 THEN 1 ELSE 0 END) AS n_resolved,
        SUM(CASE WHEN resolved_frac >= 0.80 AND is_win THEN 1 ELSE 0 END) AS n_wins,
        approx_percentile(CASE WHEN resolved_frac >= 0.80 THEN hold_s END, 0.5) AS med_hold_s,
        approx_percentile(CASE WHEN resolved_frac >= 0.80 AND is_win     THEN hold_s END, 0.5) AS med_hold_win_s,
        approx_percentile(CASE WHEN resolved_frac >= 0.80 AND NOT is_win THEN hold_s END, 0.5) AS med_hold_loss_s,
        SUM(CASE WHEN resolved_frac >= 0.80 AND hold_s <=  60 THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN resolved_frac >= 0.80 THEN 1 ELSE 0 END), 0) AS pct_le_60s,
        SUM(CASE WHEN resolved_frac >= 0.80 AND hold_s <= 300 THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN resolved_frac >= 0.80 THEN 1 ELSE 0 END), 0) AS pct_le_300s,
        SUM(CASE WHEN n_quote_buckets > 1 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS mixed_quote_share,
        SUM(pnl_usd) AS session_pnl_usd
    FROM judged
    GROUP BY 1
),

tok AS (
    SELECT
        wallet, token,
        SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out
    FROM slegs
    GROUP BY 1, 2
),

tok_j AS (
    SELECT
        wallet,
        quote_in,
        qty_sold / qty_bought AS rf,
        quote_out > quote_in * LEAST(1.0, qty_sold / qty_bought) AS is_win
    FROM tok
    WHERE qty_bought > 0
      AND quote_in   > 0
),

tok_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_token_pos,
        SUM(CASE WHEN rf >= 0.80 THEN 1 ELSE 0 END) AS rt80,
        SUM(CASE WHEN rf >= 0.80 AND is_win THEN 1 ELSE 0 END) AS tw80,
        SUM(CASE WHEN rf < 0.80 THEN quote_in ELSE 0 END) * 1.0
            / NULLIF(SUM(quote_in), 0) AS unresolved_cost_share
    FROM tok_j
    GROUP BY 1
),

tok14 AS (
    SELECT
        wallet, token,
        SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out
    FROM slegs
    WHERE block_time >= CURRENT_TIMESTAMP - INTERVAL '14' DAY
    GROUP BY 1, 2
),

tok14_j AS (
    SELECT
        wallet,
        qty_sold / qty_bought AS rf,
        quote_out > quote_in * LEAST(1.0, qty_sold / qty_bought) AS is_win
    FROM tok14
    WHERE qty_bought > 0
      AND quote_in   > 0
),

tok14_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_token_pos_14,
        SUM(CASE WHEN rf >= 0.80 AND is_win THEN 1 ELSE 0 END) * 1.0
            / COUNT(*) AS wr_last14
    FROM tok14_j
    GROUP BY 1
)

SELECT
    CAST(s.wallet AS VARCHAR) AS wallet,
    s.wallet IN (SELECT addr FROM refs) AS is_ref,
    COALESCE(w.days_active, 0) AS days_active,
    COALESCE(w.n_txs, 0) AS n_txs,
    COALESCE(w.n_fills, 0) AS n_fills,
    COALESCE(w.n_tokens, 0) AS n_tokens,
    COALESCE(w.n_to, 0) AS n_to,
    ROUND(w.swap_share, 4)   AS swap_share,
    ROUND(w.routed_share, 4) AS routed_share,
    ROUND(w.med_buy_usd, 2)  AS med_buy_usd,
    ROUND(w.usdt_share, 4)   AS usdt_share,
    ROUND(w.wbnb_share, 4)   AS wbnb_share,
    ROUND(w.usdc_share, 4)   AS usdc_share,
    ROUND(w.native_share, 4) AS native_share,
    ROUND(w.other_share, 4)  AS other_share,
    COALESCE(ss.n_sessions, 0) AS n_sessions,
    COALESCE(ss.n_resolved, 0) AS n_resolved,
    COALESCE(ss.n_wins, 0)     AS n_wins,
    ROUND(COALESCE(ss.n_wins, 0) * 1.0 / NULLIF(ss.n_resolved, 0), 4) AS wr_session,
    ROUND(ss.med_hold_s, 0)      AS med_hold_s,
    ROUND(ss.med_hold_win_s, 0)  AS med_hold_win_s,
    ROUND(ss.med_hold_loss_s, 0) AS med_hold_loss_s,
    ROUND(ss.pct_le_60s, 4)      AS pct_le_60s,
    ROUND(ss.pct_le_300s, 4)     AS pct_le_300s,
    ROUND(ss.mixed_quote_share, 4) AS mixed_quote_share,
    ROUND(ss.session_pnl_usd, 0)   AS session_pnl_usd,
    COALESCE(ts.n_token_pos, 0) AS n_token_pos,
    COALESCE(ts.rt80, 0) AS rt80,
    COALESCE(ts.tw80, 0) AS tw80,
    ROUND(ts.unresolved_cost_share, 4) AS unresolved_cost_share,
    DATE_DIFF('hour', w.last_ts, CURRENT_TIMESTAMP) AS hours_since_last,
    COALESCE(t14.n_token_pos_14, 0) AS n_token_pos_14,
    ROUND(t14.wr_last14, 4)         AS wr_last14
FROM sources s
LEFT JOIN wal w            ON s.wallet = w.wallet
LEFT JOIN sess_stats ss    ON s.wallet = ss.wallet
LEFT JOIN tok_stats  ts    ON s.wallet = ts.wallet
LEFT JOIN tok14_stats t14  ON s.wallet = t14.wallet
WHERE
    s.wallet IN (SELECT addr FROM refs)
    OR (
        COALESCE(ss.n_resolved, 0) >= 8
        AND ss.med_hold_s BETWEEN 600 AND 7200
        AND COALESCE(ss.pct_le_60s, 1) <= 0.25
        AND DATE_DIFF('hour', w.last_ts, CURRENT_TIMESTAMP) <= 168
    )
ORDER BY
    CASE WHEN s.wallet IN (SELECT addr FROM refs) THEN 1 ELSE 0 END DESC,
    w.days_active DESC,
    w.n_txs DESC
LIMIT 5000
