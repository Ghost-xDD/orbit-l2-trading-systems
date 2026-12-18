-- dune_gold_fingerprint.sql — Robinhood gold-three fingerprint.
--
-- Not a universe. No LIMIT. No WR sort. No clip band on the tape
-- (finding 8). Native ETH on this chain is 0x0, not 0xeee.
--
-- Golds (operator, 2026-09-10):
--   0x547dd6e4b0296446837d15776e1d9318ba20824f  547dd6
--   0x2a16e2aaa49774d4446b1b5732872cf932396b00  2a16
--   0x3a1345bc81e8479438234826f52e885f6817e4ef  3a13
--
-- Purpose: measure the SHARED envelope on signals the v1/v2 extractor
-- never emitted (day-to-day stability, tx gaps, hour coverage, spray)
-- so the next universe query is pinned to these three instead of to
-- 2a16's funding mix / $10-150 / pct_le_300s <= 0.25.
--
-- Known ways the old pipeline would have dropped a gold:
--   * med_buy BETWEEN 10 AND 150  — 2a16 Dune median was $176, 547dd6
--     GMGN median $183. Seed only survived via a bypass.
--   * pct_le_300s <= 0.25         — 3a13 Dune was 0.37.
--   * hours_since_last <= 168     — 547dd6 / e90c vanished from a later
--     export. Recency is a column, not a WHERE, on this probe.
--   * USDG mix / fund_l1          — 547dd6 is 0.3% USDG.
--
-- Pass: three rows, all n_txs > 0. Fail: a gold missing or n_txs = 0.
-- Then send the CSV back. Do not write a universe until this lands.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '60' DAY AS start_ts,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '60' DAY) AS start_month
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
        t.token_sold_symbol,
        t.token_bought_symbol,
        COALESCE(qs.bucket, 'other') AS sold_bucket,
        COALESCE(qb.bucket, 'other') AS bought_bucket
    FROM dex.trades t
    CROSS JOIN bounds b
    JOIN gold g ON t.tx_from = g.addr
    LEFT JOIN quotes qs ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb ON t.token_bought_address = qb.addr
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time  >= b.start_ts
),

legs0 AS (
    SELECT
        wallet, tx_to, tx_hash, evt_index, block_time, block_date, amount_usd,
        token_sold_address, token_bought_address,
        token_sold_symbol, token_bought_symbol,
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

-- Consecutive-tx gaps. First fill of the wallet is dropped (LAG null).
tx_ord AS (
    SELECT
        wallet,
        tx_hash,
        block_time,
        LAG(block_time) OVER (
            PARTITION BY wallet
            ORDER BY block_time, tx_hash
        ) AS prev_ts
    FROM (
        SELECT DISTINCT wallet, tx_hash, block_time
        FROM tape
    ) d
),

gaps AS (
    SELECT
        wallet,
        DATE_DIFF('second', prev_ts, block_time) AS gap_s
    FROM tx_ord
    WHERE prev_ts IS NOT NULL
),

gap_stats AS (
    SELECT
        wallet,
        approx_percentile(gap_s, 0.5) AS med_tx_gap_s,
        approx_percentile(gap_s, 0.1) AS p10_tx_gap_s,
        SUM(CASE WHEN gap_s <= 3  THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_gap_le_3s,
        SUM(CASE WHEN gap_s <= 15 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_gap_le_15s
    FROM gaps
    GROUP BY 1
),

-- Same UTC second, two+ distinct txs: bot burst / copy-pack fingerprint.
same_sec AS (
    SELECT
        wallet,
        SUM(CASE WHEN n_txs > 1 THEN n_txs ELSE 0 END) * 1.0
            / SUM(n_txs) AS pct_same_second
    FROM (
        SELECT
            wallet,
            DATE_TRUNC('second', block_time) AS ts,
            COUNT(DISTINCT tx_hash) AS n_txs
        FROM tape
        GROUP BY 1, 2
    ) s
    GROUP BY 1
),

daily AS (
    SELECT
        wallet,
        block_date,
        COUNT(DISTINCT tx_hash) AS n_txs,
        COUNT(DISTINCT CASE
            WHEN side IN ('buy', 'sell') THEN token
        END) AS n_tokens
    FROM legs
    GROUP BY 1, 2
),

daily_stats AS (
    SELECT
        wallet,
        COUNT(*) AS days_with_fill,
        approx_percentile(n_txs, 0.5) AS med_daily_txs,
        approx_percentile(n_txs, 0.1) AS p10_daily_txs,
        approx_percentile(n_txs, 0.9) AS p90_daily_txs,
        AVG(n_txs * 1.0) AS mean_daily_txs,
        STDDEV_SAMP(n_txs * 1.0) AS sd_daily_txs,
        approx_percentile(n_tokens, 0.5) AS med_daily_tokens
    FROM daily
    GROUP BY 1
),

weekly AS (
    SELECT
        wallet,
        DATE_TRUNC('week', block_time) AS wk,
        COUNT(DISTINCT tx_hash) AS n_txs
    FROM tape
    GROUP BY 1, 2
),

week_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_weeks_active,
        approx_percentile(n_txs, 0.5) AS med_weekly_txs,
        MIN(n_txs) AS min_weekly_txs,
        MAX(n_txs) AS max_weekly_txs
    FROM weekly
    GROUP BY 1
),

hour_hist AS (
    SELECT
        wallet,
        EXTRACT(HOUR FROM block_time) AS hr,
        COUNT(DISTINCT tx_hash) AS n
    FROM tape
    GROUP BY 1, 2
),

hour_tot AS (
    SELECT wallet, SUM(n) AS tot
    FROM hour_hist
    GROUP BY 1
),

hour_stats AS (
    SELECT
        h.wallet,
        COUNT(*) AS n_hours_used,
        -SUM((h.n * 1.0 / t.tot) * LN(h.n * 1.0 / t.tot)) AS hour_entropy
    FROM hour_hist h
    JOIN hour_tot t ON h.wallet = t.wallet
    WHERE t.tot > 0
    GROUP BY 1
),

n_hours AS (
    SELECT
        wallet,
        COUNT(DISTINCT DATE_TRUNC('hour', block_time)) AS unique_hours
    FROM tape
    GROUP BY 1
),

-- Spray: distinct memecoins bought in the same UTC minute.
minute_tok AS (
    SELECT
        wallet,
        DATE_TRUNC('minute', block_time) AS minute,
        COUNT(DISTINCT token) AS ntok
    FROM legs
    WHERE side = 'buy'
      AND token IS NOT NULL
    GROUP BY 1, 2
),

spray AS (
    SELECT
        wallet,
        approx_percentile(ntok, 0.5) AS med_tokens_per_buy_minute,
        SUM(CASE WHEN ntok >= 3 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_minutes_3plus_tokens
    FROM minute_tok
    GROUP BY 1
),

routers AS (
    SELECT
        wallet,
        tx_to,
        COUNT(DISTINCT tx_hash) AS n_txs,
        ROW_NUMBER() OVER (
            PARTITION BY wallet
            ORDER BY COUNT(DISTINCT tx_hash) DESC, CAST(tx_to AS VARCHAR)
        ) AS rk
    FROM tape
    GROUP BY 1, 2
),

router_top AS (
    SELECT
        r1.wallet,
        CAST(r1.tx_to AS VARCHAR) AS top1_to,
        r1.n_txs AS top1_n,
        CAST(r2.tx_to AS VARCHAR) AS top2_to,
        r2.n_txs AS top2_n,
        CAST(r3.tx_to AS VARCHAR) AS top3_to,
        r3.n_txs AS top3_n
    FROM routers r1
    LEFT JOIN routers r2 ON r1.wallet = r2.wallet AND r2.rk = 2
    LEFT JOIN routers r3 ON r1.wallet = r3.wallet AND r3.rk = 3
    WHERE r1.rk = 1
),

-- Highest-volume tokens that are not a known quote. If a real quote
-- (USD1 etc.) is sitting in 'other', it shows up here.
other_tok AS (
    SELECT
        wallet,
        token,
        symbol,
        n,
        ROW_NUMBER() OVER (
            PARTITION BY wallet
            ORDER BY n DESC, CAST(token AS VARCHAR)
        ) AS rk
    FROM (
        SELECT
            wallet,
            token,
            symbol,
            SUM(n) AS n
        FROM (
            SELECT
                wallet,
                token_sold_address AS token,
                token_sold_symbol AS symbol,
                COUNT(*) AS n
            FROM tape
            WHERE sold_bucket = 'other'
            GROUP BY 1, 2, 3
            UNION ALL
            SELECT
                wallet,
                token_bought_address,
                token_bought_symbol,
                COUNT(*)
            FROM tape
            WHERE bought_bucket = 'other'
            GROUP BY 1, 2, 3
        ) u
        WHERE token IS NOT NULL
        GROUP BY 1, 2, 3
    ) s
),

other_top AS (
    SELECT
        a.wallet,
        CAST(a.token AS VARCHAR) AS other1_token,
        a.symbol AS other1_symbol,
        a.n AS other1_n,
        CAST(b.token AS VARCHAR) AS other2_token,
        b.symbol AS other2_symbol,
        b.n AS other2_n
    FROM other_tok a
    LEFT JOIN other_tok b ON a.wallet = b.wallet AND b.rk = 2
    WHERE a.rk = 1
),

wal AS (
    SELECT
        wallet,
        COUNT(*) AS n_fills,
        COUNT(DISTINCT tx_hash) AS n_txs,
        COUNT(DISTINCT block_date) AS days_active,
        COUNT(DISTINCT tx_to) AS n_to,
        COUNT(DISTINCT token) AS n_tokens,
        SUM(CASE WHEN side = 'swap' THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS swap_share,
        SUM(CASE WHEN is_routed     THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS routed_share,
        SUM(CASE WHEN side = 'buy'  THEN 1 ELSE 0 END) AS n_buy_legs,
        SUM(CASE WHEN side = 'sell' THEN 1 ELSE 0 END) AS n_sell_legs,
        SUM(CASE WHEN side = 'buy' AND amount_usd > 0 THEN 1 ELSE 0 END) AS n_priced_buys,
        approx_percentile(
            CASE WHEN side = 'buy' AND amount_usd > 0 THEN amount_usd END, 0.25
        ) AS p25_buy_usd,
        approx_percentile(
            CASE WHEN side = 'buy' AND amount_usd > 0 THEN amount_usd END, 0.5
        ) AS med_buy_usd,
        approx_percentile(
            CASE WHEN side = 'buy' AND amount_usd > 0 THEN amount_usd END, 0.75
        ) AS p75_buy_usd,
        SUM(CASE WHEN quote_bucket = 'usdg'   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS usdg_share,
        SUM(CASE WHEN quote_bucket = 'weth'   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS weth_share,
        SUM(CASE WHEN quote_bucket = 'native' THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS native_share,
        SUM(CASE WHEN quote_bucket IS NULL    THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS other_share,
        MIN(block_time) AS first_ts,
        MAX(block_time) AS last_ts
    FROM legs
    GROUP BY 1
),

lagged AS (
    SELECT
        wallet, token, side, block_time, tx_hash, evt_index,
        token_qty, quote_usd, quote_bucket,
        LAG(side) OVER (
            PARTITION BY wallet, token
            ORDER BY block_time, tx_hash, evt_index
        ) AS prev_side
    FROM priced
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
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out
    FROM numbered
    WHERE session_id > 0
    GROUP BY 1, 2, 3
),

judged AS (
    SELECT
        wallet,
        qty_sold / qty_bought AS resolved_frac,
        DATE_DIFF('second', open_ts, close_ts) AS hold_s,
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
        approx_percentile(CASE WHEN resolved_frac >= 0.80 THEN hold_s END, 0.25) AS p25_hold_s,
        approx_percentile(CASE WHEN resolved_frac >= 0.80 THEN hold_s END, 0.5)  AS med_hold_s,
        approx_percentile(CASE WHEN resolved_frac >= 0.80 THEN hold_s END, 0.75) AS p75_hold_s,
        approx_percentile(CASE WHEN resolved_frac >= 0.80 AND is_win     THEN hold_s END, 0.5) AS med_hold_win_s,
        approx_percentile(CASE WHEN resolved_frac >= 0.80 AND NOT is_win THEN hold_s END, 0.5) AS med_hold_loss_s,
        SUM(CASE WHEN resolved_frac >= 0.80 AND hold_s <=    60 THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN resolved_frac >= 0.80 THEN 1 ELSE 0 END), 0) AS pct_le_60s,
        SUM(CASE WHEN resolved_frac >= 0.80 AND hold_s <=   300 THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN resolved_frac >= 0.80 THEN 1 ELSE 0 END), 0) AS pct_le_300s,
        SUM(CASE WHEN resolved_frac >= 0.80 AND hold_s >= 14400 THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN resolved_frac >= 0.80 THEN 1 ELSE 0 END), 0) AS pct_ge_4h,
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
    FROM priced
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

gold_buys AS (
    SELECT wallet, token, DATE_TRUNC('second', block_time) AS ts
    FROM priced
    WHERE side = 'buy'
),

gold_clone AS (
    SELECT
        a.wallet,
        COUNT(*) AS gold_same_second
    FROM gold_buys a
    JOIN gold_buys b
      ON a.token = b.token
     AND a.ts = b.ts
     AND a.wallet <> b.wallet
    GROUP BY 1
)

SELECT
    g.label,
    CAST(g.addr AS VARCHAR) AS wallet,
    COALESCE(w.n_txs, 0) AS n_txs,
    COALESCE(w.n_fills, 0) AS n_fills,
    COALESCE(w.days_active, 0) AS days_active,
    ROUND(COALESCE(w.days_active, 0) * 1.0 / 60.0, 3) AS day_coverage,
    DATE_DIFF('hour', w.last_ts, CURRENT_TIMESTAMP) AS hours_since_last,
    DATE_DIFF('day', w.first_ts, w.last_ts) AS span_days,
    COALESCE(w.n_tokens, 0) AS n_tokens,
    COALESCE(w.n_to, 0) AS n_to,
    ROUND(w.swap_share, 4) AS swap_share,
    ROUND(w.routed_share, 4) AS routed_share,
    COALESCE(w.n_buy_legs, 0) AS n_buy_legs,
    COALESCE(w.n_sell_legs, 0) AS n_sell_legs,
    ROUND(w.n_sell_legs * 1.0 / NULLIF(w.n_buy_legs, 0), 3) AS sell_buy_ratio,
    ROUND(w.p25_buy_usd, 2) AS p25_buy_usd,
    ROUND(w.med_buy_usd, 2) AS med_buy_usd,
    ROUND(w.p75_buy_usd, 2) AS p75_buy_usd,
    ROUND(w.usdg_share, 4) AS usdg_share,
    ROUND(w.weth_share, 4) AS weth_share,
    ROUND(w.native_share, 4) AS native_share,
    ROUND(w.other_share, 4) AS other_share,
    COALESCE(ws.n_weeks_active, 0) AS n_weeks_active,
    ROUND(ws.med_weekly_txs, 0) AS med_weekly_txs,
    COALESCE(ws.min_weekly_txs, 0) AS min_weekly_txs,
    COALESCE(ws.max_weekly_txs, 0) AS max_weekly_txs,
    ROUND(ws.min_weekly_txs * 1.0 / NULLIF(ws.max_weekly_txs, 0), 3) AS week_min_max_ratio,
    ROUND(ds.med_daily_txs, 1) AS med_daily_txs,
    ROUND(ds.p10_daily_txs, 1) AS p10_daily_txs,
    ROUND(ds.p90_daily_txs, 1) AS p90_daily_txs,
    ROUND(ds.sd_daily_txs / NULLIF(ds.mean_daily_txs, 0), 3) AS cv_daily_txs,
    ROUND(ds.med_daily_tokens, 1) AS med_daily_tokens,
    COALESCE(nh.unique_hours, 0) AS unique_hours,
    ROUND(nh.unique_hours * 1.0 / NULLIF(w.days_active, 0), 2) AS hours_per_active_day,
    COALESCE(hs.n_hours_used, 0) AS n_clock_hours_used,
    ROUND(hs.hour_entropy, 3) AS hour_entropy,
    ROUND(gs.med_tx_gap_s, 0) AS med_tx_gap_s,
    ROUND(gs.p10_tx_gap_s, 0) AS p10_tx_gap_s,
    ROUND(gs.pct_gap_le_3s, 4) AS pct_gap_le_3s,
    ROUND(gs.pct_gap_le_15s, 4) AS pct_gap_le_15s,
    ROUND(ssc.pct_same_second, 4) AS pct_same_second,
    ROUND(sp.med_tokens_per_buy_minute, 2) AS med_tokens_per_buy_minute,
    ROUND(sp.pct_minutes_3plus_tokens, 4) AS pct_minutes_3plus_tokens,
    COALESCE(ss.n_sessions, 0) AS n_sessions,
    COALESCE(ss.n_resolved, 0) AS n_resolved,
    COALESCE(ss.n_wins, 0) AS n_wins,
    ROUND(ss.n_wins * 1.0 / NULLIF(ss.n_resolved, 0), 4) AS wr_session,
    ROUND(ss.p25_hold_s, 0) AS p25_hold_s,
    ROUND(ss.med_hold_s, 0) AS med_hold_s,
    ROUND(ss.p75_hold_s, 0) AS p75_hold_s,
    ROUND(ss.med_hold_win_s, 0) AS med_hold_win_s,
    ROUND(ss.med_hold_loss_s, 0) AS med_hold_loss_s,
    ROUND(ss.pct_le_60s, 4) AS pct_le_60s,
    ROUND(ss.pct_le_300s, 4) AS pct_le_300s,
    ROUND(ss.pct_ge_4h, 4) AS pct_ge_4h,
    ROUND(ss.session_pnl_usd, 0) AS session_pnl_usd,
    COALESCE(ts.n_token_pos, 0) AS n_token_pos,
    COALESCE(ts.rt80, 0) AS rt80,
    COALESCE(ts.tw80, 0) AS tw80,
    ROUND(ts.tw80 * 1.0 / NULLIF(ts.rt80, 0), 4) AS wr_token_r80,
    ROUND(ts.unresolved_cost_share, 4) AS unresolved_cost_share,
    COALESCE(gc.gold_same_second, 0) AS gold_same_second,
    rt.top1_to,
    COALESCE(rt.top1_n, 0) AS top1_n,
    ROUND(rt.top1_n * 1.0 / NULLIF(w.n_txs, 0), 4) AS top1_share,
    rt.top2_to,
    COALESCE(rt.top2_n, 0) AS top2_n,
    rt.top3_to,
    COALESCE(rt.top3_n, 0) AS top3_n,
    ot.other1_symbol,
    ot.other1_token,
    COALESCE(ot.other1_n, 0) AS other1_n,
    ot.other2_symbol,
    ot.other2_token,
    COALESCE(ot.other2_n, 0) AS other2_n
FROM gold g
LEFT JOIN wal         w   ON g.addr = w.wallet
LEFT JOIN daily_stats ds  ON g.addr = ds.wallet
LEFT JOIN week_stats  ws  ON g.addr = ws.wallet
LEFT JOIN hour_stats  hs  ON g.addr = hs.wallet
LEFT JOIN n_hours     nh  ON g.addr = nh.wallet
LEFT JOIN gap_stats   gs  ON g.addr = gs.wallet
LEFT JOIN same_sec    ssc ON g.addr = ssc.wallet
LEFT JOIN spray       sp  ON g.addr = sp.wallet
LEFT JOIN sess_stats  ss  ON g.addr = ss.wallet
LEFT JOIN tok_stats   ts  ON g.addr = ts.wallet
LEFT JOIN gold_clone  gc  ON g.addr = gc.wallet
LEFT JOIN router_top rt  ON g.addr = rt.wallet
LEFT JOIN other_top   ot  ON g.addr = ot.wallet
ORDER BY g.label
