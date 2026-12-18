-- dune_rh_consistent.sql — Robinhood 60d, wallets that keep winning.
--
-- Nansen PnL rank and 2a16-shape screens both miss this. This is the
-- GMGN frame (one row per token, cash-out vs cash-in, dead bag = loss)
-- plus week-to-week green rate and recency, on ALL tokens not just $1M
-- names. be4eba is force-included as calibration; 652c is force-included
-- as the known invert (high session WR, ~10% GMGN) and should FAIL.
--
-- Paste into Dune. Expect a few minutes. Send the CSV back.
-- After it lands, GMGN-check every non-gold survivor (stats + 30d wr).
-- Do not copy from Dune WR alone.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month,
        CURRENT_TIMESTAMP - INTERVAL '30' DAY AS half_cut
),

gold AS (
    SELECT addr, label
    FROM (
        VALUES
            (0xbe4eba417999c7269c6d631eaef82ad3f2bcdd9e, 'be4eba'),
            (0x2a16e2aaa49774d4446b1b5732872cf932396b00, '2a16'),
            (0x547dd6e4b0296446837d15776e1d9318ba20824f, '547dd6'),
            (0x3a1345bc81e8479438234826f52e885f6817e4ef, '3a13'),
            (0x652c7044fc27da2cec992c9df4cdc69af35d6df0, 'invert_652c')
    ) AS t(addr, label)
),

quotes AS (
    SELECT addr, bucket
    FROM (
        VALUES
            (0x5fc5360d0400a0fd4f2af552add042d716f1d168, 'usdg'),
            (0x0bd7d308f8e1639fab988df18a8011f41eacad73, 'weth'),
            (0x0000000000000000000000000000000000000000, 'native')
    ) AS t(addr, bucket)
),

tape AS (
    SELECT
        t.tx_from AS wallet,
        t.tx_hash,
        t.evt_index,
        t.block_time,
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
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
),

legs0 AS (
    SELECT
        wallet, tx_hash, evt_index, block_time, amount_usd,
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
        l.wallet, l.tx_hash, l.block_time, l.side, l.token, l.token_qty,
        l.quote_qty * r.usd_per_unit AS quote_usd
    FROM legs l
    JOIN qrate r ON l.quote_bucket = r.quote_bucket
    WHERE l.side IN ('buy', 'sell')
      AND NOT l.is_routed
      AND l.token IS NOT NULL
      AND l.token_qty > 0
      AND l.quote_qty > 0
),

tok AS (
    SELECT
        wallet, token,
        MIN(CASE WHEN side = 'buy' THEN block_time END) AS first_buy_ts,
        MAX(block_time) AS last_ts,
        SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out,
        SUM(CASE WHEN side = 'buy'  THEN 1 ELSE 0 END) AS n_buys,
        SUM(CASE WHEN side = 'sell' THEN 1 ELSE 0 END) AS n_sells
    FROM priced
    GROUP BY 1, 2
    HAVING SUM(CASE WHEN side = 'buy' THEN token_qty ELSE 0 END) > 0
       AND SUM(CASE WHEN side = 'buy' THEN quote_usd ELSE 0 END) > 0
),

tokj AS (
    SELECT
        t.*,
        qty_sold / qty_bought AS rf,
        quote_out - quote_in AS realized_pnl,
        (quote_out > quote_in) AS win_allin,
        (first_buy_ts >= b.half_cut) AS entered_recent,
        (last_ts      >= b.half_cut) AS active_recent
    FROM tok t
    CROSS JOIN bounds b
),

-- Keep wallets with enough tokens to judge, plus calibration rows.
cands AS (
    SELECT wallet
    FROM tok
    GROUP BY 1
    HAVING COUNT(*) >= 20
    UNION
    SELECT addr FROM gold
),

ranked AS (
    SELECT
        j.wallet, j.realized_pnl,
        ROW_NUMBER() OVER (PARTITION BY j.wallet ORDER BY j.realized_pnl DESC) AS rn
    FROM tokj j
    JOIN cands c ON j.wallet = c.wallet
    WHERE j.realized_pnl > 0
),

top3 AS (
    SELECT
        wallet,
        SUM(CASE WHEN rn <= 3 THEN realized_pnl ELSE 0 END)
            / NULLIF(SUM(realized_pnl), 0) AS top3_win_share
    FROM ranked
    GROUP BY 1
),

wr AS (
    SELECT
        j.wallet,
        COUNT(*) AS n_tokens,
        SUM(CASE WHEN active_recent THEN 1 ELSE 0 END) AS n_tok_30,
        SUM(CASE WHEN NOT active_recent THEN 1 ELSE 0 END) AS n_tok_older,
        SUM(CASE WHEN win_allin THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS tok_wr_allin,
        SUM(CASE WHEN active_recent AND win_allin THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN active_recent THEN 1 ELSE 0 END), 0) AS tok_wr_allin_30,
        SUM(CASE WHEN NOT active_recent AND win_allin THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN NOT active_recent THEN 1 ELSE 0 END), 0) AS tok_wr_allin_older,
        SUM(CASE WHEN rf < 0.20 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_tok_dead,
        SUM(CASE WHEN qty_sold = 0 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_tok_never_sold,
        SUM(CASE WHEN qty_sold > qty_bought * 1.05 THEN 1 ELSE 0 END) * 1.0
            / COUNT(*) AS pct_oversold,
        SUM(realized_pnl) AS realized_pnl_60d,
        SUM(CASE WHEN active_recent THEN realized_pnl ELSE 0 END) AS realized_pnl_30d,
        approx_percentile(quote_in, 0.5) AS med_cost_usd,
        approx_percentile(n_buys + n_sells, 0.5) AS med_legs_per_token
    FROM tokj j
    JOIN cands c ON j.wallet = c.wallet
    GROUP BY 1
),

-- Week a token last printed, not cashflow week (a buy week can look red
-- on a winner). Need enough close-weeks so one moon doesn't carry it.
weekly AS (
    SELECT
        wallet,
        COUNT(*) AS n_close_weeks,
        SUM(CASE WHEN wk_pnl > 0 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_weeks_green,
        approx_percentile(wk_pnl, 0.5) AS med_week_pnl,
        MIN(wk_pnl) AS worst_week_pnl
    FROM (
        SELECT
            j.wallet,
            DATE_TRUNC('week', j.last_ts) AS wk,
            SUM(j.realized_pnl) AS wk_pnl
        FROM tokj j
        JOIN cands c ON j.wallet = c.wallet
        GROUP BY 1, 2
    ) w
    GROUP BY 1
),

act AS (
    SELECT
        p.wallet,
        COUNT(DISTINCT DATE_TRUNC('week', p.block_time)) AS n_active_weeks,
        COUNT(DISTINCT DATE(p.block_time)) AS days_active,
        COUNT(DISTINCT p.tx_hash) AS n_txs,
        MAX(p.block_time) AS last_ts,
        approx_percentile(CASE WHEN p.side = 'buy' THEN p.quote_usd END, 0.5) AS med_buy_usd
    FROM priced p
    JOIN cands c ON p.wallet = c.wallet
    GROUP BY 1
)

SELECT
    CAST(w.wallet AS VARCHAR) AS wallet,
    w.wallet IN (SELECT addr FROM gold) AS is_gold,
    g.label,
    w.n_tokens,
    w.n_tok_30,
    w.n_tok_older,
    ROUND(w.tok_wr_allin, 3) AS tok_wr_allin,
    ROUND(w.tok_wr_allin_30, 3) AS tok_wr_allin_30,
    ROUND(w.tok_wr_allin_older, 3) AS tok_wr_allin_older,
    ROUND(w.pct_tok_dead, 3) AS pct_tok_dead,
    ROUND(w.pct_tok_never_sold, 3) AS pct_tok_never_sold,
    ROUND(w.pct_oversold, 3) AS pct_oversold,
    ROUND(COALESCE(t3.top3_win_share, 0), 3) AS top3_win_share,
    a.n_active_weeks,
    wk.n_close_weeks,
    ROUND(wk.pct_weeks_green, 3) AS pct_weeks_green,
    ROUND(wk.med_week_pnl, 0) AS med_week_pnl,
    ROUND(wk.worst_week_pnl, 0) AS worst_week_pnl,
    ROUND(w.realized_pnl_60d, 0) AS realized_pnl_60d,
    ROUND(w.realized_pnl_30d, 0) AS realized_pnl_30d,
    ROUND(w.med_cost_usd, 0) AS med_cost_usd,
    ROUND(w.med_legs_per_token, 1) AS med_legs_per_token,
    a.days_active,
    a.n_txs,
    ROUND(a.n_txs * 1.0 / NULLIF(w.n_tokens, 0), 1) AS txs_per_token,
    ROUND(a.med_buy_usd, 0) AS med_buy_usd,
    DATE_DIFF('hour', a.last_ts, CURRENT_TIMESTAMP) AS hours_since_last
FROM wr w
LEFT JOIN gold   g  ON w.wallet = g.addr
LEFT JOIN top3   t3 ON w.wallet = t3.wallet
LEFT JOIN weekly wk ON w.wallet = wk.wallet
LEFT JOIN act    a  ON w.wallet = a.wallet
WHERE
    w.wallet IN (SELECT addr FROM gold)
    OR (
        w.n_tokens >= 25
        AND w.n_tok_30 >= 12
        AND w.n_tok_older >= 8
        AND wk.n_close_weeks >= 6
        AND a.n_active_weeks >= 6
        AND w.tok_wr_allin_30 >= 0.70
        AND w.tok_wr_allin_older >= 0.55
        AND w.tok_wr_allin_30 >= COALESCE(w.tok_wr_allin_older, 0) - 0.10
        AND wk.pct_weeks_green >= 0.75
        AND COALESCE(t3.top3_win_share, 1) <= 0.35
        AND w.pct_tok_dead <= 0.12
        AND w.pct_oversold <= 0.05
        AND wk.worst_week_pnl > -5000
        AND w.realized_pnl_30d >= 3000
        AND COALESCE(a.n_txs, 0) * 1.0 / NULLIF(w.n_tokens, 0) <= 100
        AND DATE_DIFF('hour', a.last_ts, CURRENT_TIMESTAMP) <= 72
    )
ORDER BY
    CASE WHEN w.wallet IN (SELECT addr FROM gold) THEN 1 ELSE 0 END DESC,
    w.tok_wr_allin_30 DESC,
    wk.pct_weeks_green DESC
LIMIT 500
