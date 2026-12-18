-- dune_rh_big_token_traders.sql — token-first grinder generator, Robinhood, 60d.
--
-- Inverts the wallet-first approach. Step 1 builds the set of tokens that
-- actually became something (default: >= $1M quote-side volume, >= 500
-- distinct traders, traded on >= 7 days). Step 2 scores every wallet ON
-- THOSE TOKENS ONLY, in GMGN's frame (per token, cash out vs cash in,
-- held/dead bag = loss). Step 3 pulls the survivors' full 60d tape for
-- tempo and totals, so we can see whether a wallet is a large-cap
-- specialist or a sprayer who happened to touch a few big tokens.
--
-- Why this structurally excludes launch snipers: their edge is on tokens
-- that never make the set. And entry_cum_vol (the token's cumulative
-- volume at the moment of the wallet's FIRST buy) separates "bought it
-- at $8k because they were first" from "bought it at $600k because they
-- trade things that already have a market". The second is copyable.
--
-- No seed envelope. The three golds are force-included, flagged, and
-- otherwise treated like everyone else. If they don't show up in the
-- pool that's information, not a bug.
--
-- Thresholds to tune after dune_rh_big_tokens.sql comes back:
--   big_tokens WHERE clause      (vol / traders / days)
--   cands      n_big >= 10       (how many big tokens a wallet must have traded)
--   final      entry_cum_vol bar ($250k)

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
            (0x547dd6e4b0296446837d15776e1d9318ba20824f, '547dd6'),
            (0x2a16e2aaa49774d4446b1b5732872cf932396b00, '2a16'),
            (0x3a1345bc81e8479438234826f52e885f6817e4ef, '3a13')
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
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
),

legs0 AS (
    SELECT
        wallet, tx_to, tx_hash, evt_index, block_time, block_date, amount_usd,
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

-- every priced, non-routed buy/sell leg on the chain, 60d
plegs AS (
    SELECT
        l.wallet, l.tx_to, l.tx_hash, l.evt_index, l.block_time, l.block_date,
        l.side, l.token, l.token_qty, l.amount_usd,
        l.quote_qty * r.usd_per_unit AS quote_usd
    FROM legs l
    JOIN qrate r ON l.quote_bucket = r.quote_bucket
    WHERE l.side IN ('buy', 'sell')
      AND NOT l.is_routed
      AND l.token IS NOT NULL
      AND l.token_qty > 0
      AND l.quote_qty > 0
),

-- ---------- step 1: the token set ----------
token_stats AS (
    SELECT
        token,
        SUM(quote_usd) AS vol_usd,
        COUNT(DISTINCT wallet) AS traders,
        COUNT(DISTINCT block_date) AS n_days,
        MIN(block_time) AS first_ts
    FROM plegs
    GROUP BY 1
),

big_tokens AS (
    SELECT token, vol_usd, traders, first_ts
    FROM token_stats
    WHERE vol_usd >= 1000000
      AND traders >= 500
      AND n_days  >= 7
),

-- all legs on big tokens, with the token's cumulative volume BEFORE
-- each leg — i.e. how established the token was at that moment
stream AS (
    SELECT
        p.*,
        bt.first_ts AS token_first_ts,
        COALESCE(SUM(p.quote_usd) OVER (
            PARTITION BY p.token
            ORDER BY p.block_time, p.tx_hash, p.evt_index
            ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING
        ), 0) AS cum_vol_before
    FROM plegs p
    JOIN big_tokens bt ON p.token = bt.token
),

-- ---------- step 2: wallet x big-token, GMGN frame ----------
wtok AS (
    SELECT
        wallet, token,
        MIN(CASE WHEN side = 'buy' THEN block_time END) AS first_buy_ts,
        MIN_BY(CASE WHEN side = 'buy' THEN cum_vol_before END,
               CASE WHEN side = 'buy' THEN block_time END) AS entry_cum_vol,
        MIN(token_first_ts) AS token_first_ts,
        SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out,
        MAX(block_time) AS last_ts
    FROM stream
    GROUP BY 1, 2
    HAVING SUM(CASE WHEN side = 'buy' THEN token_qty ELSE 0 END) > 0
       AND SUM(CASE WHEN side = 'buy' THEN quote_usd ELSE 0 END) > 0
),

wtokj AS (
    SELECT
        w.*,
        qty_sold / qty_bought AS rf,
        quote_out - quote_in AS realized_pnl,
        (quote_out > quote_in) AS win_allin,
        (last_ts >= b.half_cut) AS active_recent,
        DATE_DIFF('minute', token_first_ts, first_buy_ts) AS entry_age_min
    FROM wtok w
    CROSS JOIN bounds b
),

ranked AS (
    SELECT
        wallet, realized_pnl,
        ROW_NUMBER() OVER (PARTITION BY wallet ORDER BY realized_pnl DESC) AS rn
    FROM wtokj
    WHERE realized_pnl > 0
),

top3 AS (
    SELECT
        wallet,
        SUM(CASE WHEN rn <= 3 THEN realized_pnl ELSE 0 END)
            / NULLIF(SUM(realized_pnl), 0) AS top3_win_share
    FROM ranked
    GROUP BY 1
),

wbig AS (
    SELECT
        wallet,
        COUNT(*) AS n_big,
        SUM(CASE WHEN win_allin THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS wr_big,
        SUM(CASE WHEN active_recent THEN 1 ELSE 0 END) AS n_big_30,
        SUM(CASE WHEN active_recent AND win_allin THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN active_recent THEN 1 ELSE 0 END), 0) AS wr_big_30,
        SUM(CASE WHEN NOT active_recent AND win_allin THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN NOT active_recent THEN 1 ELSE 0 END), 0) AS wr_big_older,
        SUM(realized_pnl) AS pnl_big,
        SUM(CASE WHEN realized_pnl > 0 THEN realized_pnl ELSE 0 END)
            / NULLIF(ABS(SUM(CASE WHEN realized_pnl < 0 THEN realized_pnl ELSE 0 END)), 0) AS profit_factor_big,
        SUM(CASE WHEN rf < 0.20 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_dead_big,
        approx_percentile(quote_in, 0.5) AS med_cost_per_token,
        approx_percentile(realized_pnl / quote_in, 0.5) AS med_ret_per_token,
        approx_percentile(entry_cum_vol, 0.5) AS med_entry_cum_vol,
        SUM(CASE WHEN entry_cum_vol >= 250000 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_entry_after_250k,
        SUM(CASE WHEN entry_age_min < 30 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_entry_lt_30m,
        approx_percentile(entry_age_min * 1.0 / 60, 0.5) AS med_entry_age_h
    FROM wtokj
    GROUP BY 1
),

cands AS (
    SELECT w.*
    FROM wbig w
    WHERE w.wallet IN (SELECT addr FROM gold)
       OR (
            NOT STARTS_WITH(LOWER(CAST(w.wallet AS VARCHAR)), '0x000000')
            AND w.n_big >= 10
            AND w.pnl_big > 0
       )
),

-- ---------- step 3: survivors' full tape ----------
-- sessions on big tokens: hold time + weekly consistency
clegs AS (
    SELECT s.wallet, s.token, s.side, s.block_time, s.tx_hash, s.evt_index,
           s.token_qty, s.quote_usd
    FROM stream s
    JOIN cands c ON s.wallet = c.wallet
),

lagged AS (
    SELECT
        *,
        LAG(side) OVER (
            PARTITION BY wallet, token
            ORDER BY block_time, tx_hash, evt_index
        ) AS prev_side
    FROM clegs
),

numbered AS (
    SELECT
        wallet, token, side, block_time, token_qty, quote_usd,
        SUM(CASE WHEN side = 'buy' AND COALESCE(prev_side, 'sell') = 'sell'
                 THEN 1 ELSE 0 END) OVER (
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
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out
    FROM numbered
    WHERE session_id > 0
    GROUP BY 1, 2, 3
),

sess_j AS (
    SELECT
        wallet,
        DATE_DIFF('second', open_ts, close_ts) AS hold_s,
        DATE_TRUNC('week', close_ts) AS wk,
        quote_out - quote_in * LEAST(1.0, qty_sold / qty_bought) AS pnl_usd,
        qty_sold / qty_bought AS rf
    FROM sessions
    WHERE qty_bought > 0 AND quote_in > 0
      AND open_ts IS NOT NULL AND close_ts IS NOT NULL
),

hold AS (
    SELECT
        wallet,
        COUNT(*) AS n_sessions,
        approx_percentile(CASE WHEN rf >= 0.8 THEN hold_s END, 0.5) AS med_hold_s,
        SUM(CASE WHEN rf >= 0.8 AND hold_s <= 60 THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN rf >= 0.8 THEN 1 ELSE 0 END), 0) AS pct_hold_le_60s
    FROM sess_j
    GROUP BY 1
),

weekly AS (
    SELECT
        wallet,
        COUNT(*) AS n_weeks,
        SUM(CASE WHEN wk_pnl > 0 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_weeks_green,
        approx_percentile(wk_pnl, 0.5) AS med_week_pnl,
        MIN(wk_pnl) AS worst_week_pnl
    FROM (
        SELECT wallet, wk, SUM(pnl_usd) AS wk_pnl
        FROM sess_j
        GROUP BY 1, 2
    ) w
    GROUP BY 1
),

-- totals across ALL tokens (big or not): specialist vs sprayer
alltok AS (
    SELECT
        p.wallet, p.token,
        SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out
    FROM plegs p
    JOIN cands c ON p.wallet = c.wallet
    GROUP BY 1, 2
    HAVING SUM(CASE WHEN side = 'buy' THEN quote_usd ELSE 0 END) > 0
),

totals AS (
    SELECT
        wallet,
        COUNT(*) AS n_tokens_all,
        SUM(CASE WHEN quote_out > quote_in THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS wr_all,
        SUM(quote_out - quote_in) AS pnl_all
    FROM alltok
    GROUP BY 1
),

ctape AS (
    SELECT t.wallet, t.tx_to, t.tx_hash, t.block_time, t.block_date, t.amount_usd,
           t.sold_bucket, t.bought_bucket
    FROM tape t
    JOIN cands c ON t.wallet = c.wallet
),

activity AS (
    SELECT
        wallet,
        COUNT(DISTINCT tx_hash) AS n_txs,
        COUNT(DISTINCT block_date) AS days_active,
        COUNT(DISTINCT tx_to) AS n_to,
        MAX(block_time) AS last_ts,
        approx_percentile(
            CASE WHEN sold_bucket <> 'other' AND bought_bucket = 'other' AND amount_usd > 0
                 THEN amount_usd END, 0.5) AS med_buy_usd
    FROM ctape
    GROUP BY 1
),

tx_ord AS (
    SELECT
        wallet, block_time,
        LAG(block_time) OVER (PARTITION BY wallet ORDER BY block_time, tx_hash) AS prev_ts
    FROM (SELECT DISTINCT wallet, tx_hash, block_time FROM ctape) d
),

tempo AS (
    SELECT
        wallet,
        approx_percentile(DATE_DIFF('second', prev_ts, block_time), 0.5) AS med_tx_gap_s,
        SUM(CASE WHEN DATE_DIFF('second', prev_ts, block_time) = 0 THEN 1 ELSE 0 END) * 1.0
            / COUNT(*) AS pct_same_second
    FROM tx_ord
    WHERE prev_ts IS NOT NULL
    GROUP BY 1
)

SELECT
    CAST(c.wallet AS VARCHAR) AS wallet,
    c.wallet IN (SELECT addr FROM gold) AS is_gold,
    g.label,
    -- big-token performance (GMGN frame)
    c.n_big,
    c.n_big_30,
    ROUND(c.wr_big, 3) AS wr_big,
    ROUND(c.wr_big_30, 3) AS wr_big_30,
    ROUND(c.wr_big_older, 3) AS wr_big_older,
    ROUND(c.pnl_big, 0) AS pnl_big,
    ROUND(c.profit_factor_big, 2) AS profit_factor_big,
    ROUND(c.med_ret_per_token, 3) AS med_ret_per_token,
    ROUND(c.pct_dead_big, 3) AS pct_dead_big,
    ROUND(t3.top3_win_share, 3) AS top3_win_share,
    ROUND(c.med_cost_per_token, 0) AS med_cost_per_token,
    -- what the token looked like when they bought
    ROUND(c.med_entry_cum_vol, 0) AS med_entry_cum_vol,
    ROUND(c.pct_entry_after_250k, 3) AS pct_entry_after_250k,
    ROUND(c.pct_entry_lt_30m, 3) AS pct_entry_lt_30m,
    ROUND(c.med_entry_age_h, 1) AS med_entry_age_h,
    -- consistency
    wk.n_weeks,
    ROUND(wk.pct_weeks_green, 3) AS pct_weeks_green,
    ROUND(wk.med_week_pnl, 0) AS med_week_pnl,
    ROUND(wk.worst_week_pnl, 0) AS worst_week_pnl,
    -- tempo
    h.n_sessions,
    ROUND(h.med_hold_s, 0) AS med_hold_s,
    ROUND(h.pct_hold_le_60s, 3) AS pct_hold_le_60s,
    ROUND(tp.med_tx_gap_s, 0) AS med_tx_gap_s,
    ROUND(tp.pct_same_second, 3) AS pct_same_second,
    -- specialist vs sprayer
    tt.n_tokens_all,
    ROUND(c.n_big * 1.0 / NULLIF(tt.n_tokens_all, 0), 3) AS big_share,
    ROUND(tt.wr_all, 3) AS wr_all,
    ROUND(tt.pnl_all, 0) AS pnl_all,
    -- activity / anti-farm
    a.days_active,
    a.n_txs,
    a.n_to,
    ROUND(a.n_txs * 1.0 / NULLIF(tt.n_tokens_all, 0), 1) AS txs_per_token,
    ROUND(a.med_buy_usd, 0) AS med_buy_usd,
    DATE_DIFF('hour', a.last_ts, CURRENT_TIMESTAMP) AS hours_since_last
FROM cands c
LEFT JOIN gold     g  ON c.wallet = g.addr
LEFT JOIN top3     t3 ON c.wallet = t3.wallet
LEFT JOIN hold     h  ON c.wallet = h.wallet
LEFT JOIN weekly   wk ON c.wallet = wk.wallet
LEFT JOIN totals   tt ON c.wallet = tt.wallet
LEFT JOIN activity a  ON c.wallet = a.wallet
LEFT JOIN tempo    tp ON c.wallet = tp.wallet
WHERE
    c.wallet IN (SELECT addr FROM gold)
    OR (
        c.wr_big >= 0.50
        AND COALESCE(wk.n_weeks, 0) >= 4
        AND COALESCE(h.med_hold_s, 0) >= 120
        AND COALESCE(h.pct_hold_le_60s, 1) <= 0.25
        AND COALESCE(tp.pct_same_second, 1) <= 0.15
        AND a.n_txs * 1.0 / NULLIF(tt.n_tokens_all, 0) <= 100
        AND a.days_active >= 20
        AND DATE_DIFF('hour', a.last_ts, CURRENT_TIMESTAMP) <= 168
    )
ORDER BY
    CASE WHEN c.wallet IN (SELECT addr FROM gold) THEN 1 ELSE 0 END DESC,
    c.wr_big DESC,
    wk.pct_weeks_green DESC
LIMIT 2000
