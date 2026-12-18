-- dune_grinders_gold.sql — Robinhood universe, gold-three envelope.
--
-- Feature extractor. No WR gate, no WR sort, no clip band on the tape
-- (finding 8). Native ETH is 0x0, not 0xeee.
--
-- Envelope pinned from research/dune/out/dune_gold_fingerprint.csv
-- (2026-09-11). Rails are the INTERSECTION of 547dd6 / 2a16 / 3a13, not
-- 2a16's funding mix. Force-include the three; if any is missing, throw
-- the CSV out.
--
-- Old gates this file deliberately does not use:
--   med_buy 10-150     — 2a16 $179, 547dd6 $159
--   n_txs < 16000      — 547dd6 is 24,980
--   pct_le_300s <= 0.25 — 3a13 is 0.38
--   USDG mix / fund_l1 — 547dd6 / 3a13 are WETH-heavy
--   24h sleep schedule — 547dd6 is 23 hours/active day
--   flat weekly volume  — 3a13 has a 1-tx week; 2a16 CV = 1.0
--
-- ORDER BY is_gold, days_active, n_tokens. Not wr_session, not PnL.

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

skip_from AS (
    SELECT addr
    FROM (
        VALUES
            (0x8366a39cc670b4001a1121b8f6a443a643e40951),
            (0xe492912f37c2a4eca45d42dc67548f4c6cd7ce2b),
            (0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc)
    ) AS t(addr)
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
      AND t.tx_from NOT IN (SELECT addr FROM skip_from)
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
            CASE WHEN side = 'buy' AND amount_usd > 0 THEN amount_usd END, 0.5
        ) AS med_buy_usd,
        SUM(CASE WHEN quote_bucket = 'usdg'   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS usdg_share,
        SUM(CASE WHEN quote_bucket = 'weth'   THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS weth_share,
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
        w.wallet IN (SELECT addr FROM gold)
        OR (
            NOT STARTS_WITH(LOWER(CAST(w.wallet AS VARCHAR)), '0x000000')
            AND w.days_active >= 40
            AND w.n_txs >= 800
            AND w.n_txs < 80000
            AND w.n_tokens >= 200
            AND w.n_to <= 30
            AND w.swap_share <= 0.45
            AND w.n_priced_buys >= 40
            AND w.med_buy_usd BETWEEN 50 AND 350
            AND w.n_sell_legs * 1.0 / NULLIF(w.n_buy_legs, 0) >= 0.55
            AND DATE_DIFF('hour', w.last_ts, CURRENT_TIMESTAMP) <= 336
        )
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

slegs AS (
    SELECT
        l.wallet, l.tx_hash, l.evt_index, l.block_time, l.side, l.token,
        l.token_qty, l.quote_bucket, l.is_routed,
        l.quote_qty * r.usd_per_unit AS quote_usd
    FROM legs l
    JOIN eligible e ON l.wallet = e.wallet
    JOIN qrate r ON l.quote_bucket = r.quote_bucket
    WHERE l.side IN ('buy', 'sell')
      AND NOT l.is_routed
      AND l.token IS NOT NULL
      AND l.token_qty > 0
      AND l.quote_qty > 0
),

etape AS (
    SELECT t.wallet, t.tx_hash, t.block_time, t.block_date
    FROM tape t
    JOIN eligible e ON t.wallet = e.wallet
),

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
        FROM etape
    ) d
),

gap_stats AS (
    SELECT
        wallet,
        approx_percentile(gap_s, 0.5) AS med_tx_gap_s,
        SUM(CASE WHEN gap_s <= 3 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_gap_le_3s
    FROM (
        SELECT wallet, DATE_DIFF('second', prev_ts, block_time) AS gap_s
        FROM tx_ord
        WHERE prev_ts IS NOT NULL
    ) g
    GROUP BY 1
),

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
        FROM etape
        GROUP BY 1, 2
    ) s
    GROUP BY 1
),

spray AS (
    SELECT
        wallet,
        approx_percentile(ntok, 0.5) AS med_tokens_per_buy_minute,
        SUM(CASE WHEN ntok >= 3 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_minutes_3plus_tokens
    FROM (
        SELECT
            wallet,
            DATE_TRUNC('minute', block_time) AS minute,
            COUNT(DISTINCT token) AS ntok
        FROM slegs
        WHERE side = 'buy'
        GROUP BY 1, 2
    ) m
    GROUP BY 1
),

daily_stats AS (
    SELECT
        wallet,
        approx_percentile(n_txs, 0.5) AS med_daily_txs,
        STDDEV_SAMP(n_txs * 1.0) / NULLIF(AVG(n_txs * 1.0), 0) AS cv_daily_txs
    FROM (
        SELECT wallet, block_date, COUNT(DISTINCT tx_hash) AS n_txs
        FROM etape
        GROUP BY 1, 2
    ) d
    GROUP BY 1
),

week_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_weeks_active
    FROM (
        SELECT wallet, DATE_TRUNC('week', block_time) AS wk
        FROM etape
        GROUP BY 1, 2
    ) w
    GROUP BY 1
),

lagged AS (
    SELECT
        wallet, token, side, block_time, tx_hash, evt_index,
        token_qty, quote_usd,
        LAG(side) OVER (
            PARTITION BY wallet, token
            ORDER BY block_time, tx_hash, evt_index
        ) AS prev_side
    FROM slegs
),

numbered AS (
    SELECT
        wallet, token, side, block_time, token_qty, quote_usd,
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

sess_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_sessions,
        SUM(CASE WHEN resolved_frac >= 0.80 THEN 1 ELSE 0 END) AS n_resolved,
        SUM(CASE WHEN resolved_frac >= 0.80 AND is_win THEN 1 ELSE 0 END) AS n_wins,
        approx_percentile(CASE WHEN resolved_frac >= 0.80 THEN hold_s END, 0.5) AS med_hold_s,
        SUM(CASE WHEN resolved_frac >= 0.80 AND hold_s <=  60 THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN resolved_frac >= 0.80 THEN 1 ELSE 0 END), 0) AS pct_le_60s,
        SUM(CASE WHEN resolved_frac >= 0.80 AND hold_s <= 300 THEN 1 ELSE 0 END) * 1.0
            / NULLIF(SUM(CASE WHEN resolved_frac >= 0.80 THEN 1 ELSE 0 END), 0) AS pct_le_300s,
        SUM(pnl_usd) AS session_pnl_usd
    FROM (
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
    ) j
    GROUP BY 1
),

tok_stats AS (
    SELECT
        wallet,
        COUNT(*) AS n_token_pos,
        SUM(CASE WHEN rf >= 0.80 THEN 1 ELSE 0 END) AS rt80,
        SUM(CASE WHEN rf >= 0.80 AND is_win THEN 1 ELSE 0 END) AS tw80,
        SUM(CASE WHEN rf < 0.80 THEN quote_in ELSE 0 END) * 1.0
            / NULLIF(SUM(quote_in), 0) AS unresolved_cost_share
    FROM (
        SELECT
            wallet,
            quote_in,
            qty_sold / qty_bought AS rf,
            quote_out > quote_in * LEAST(1.0, qty_sold / qty_bought) AS is_win
        FROM (
            SELECT
                wallet, token,
                SUM(CASE WHEN side = 'buy'  THEN token_qty ELSE 0 END) AS qty_bought,
                SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
                SUM(CASE WHEN side = 'buy'  THEN quote_usd ELSE 0 END) AS quote_in,
                SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out
            FROM slegs
            GROUP BY 1, 2
        ) tok
        WHERE qty_bought > 0
          AND quote_in   > 0
    ) tj
    GROUP BY 1
),

gold_buys AS (
    SELECT token, DATE_TRUNC('second', block_time) AS ts
    FROM slegs
    WHERE side = 'buy'
      AND wallet IN (SELECT addr FROM gold)
),

clone AS (
    SELECT
        p.wallet,
        COUNT(*) AS gold_same_second
    FROM slegs p
    JOIN gold_buys g
      ON p.token = g.token
     AND DATE_TRUNC('second', p.block_time) = g.ts
    WHERE p.side = 'buy'
      AND p.wallet NOT IN (SELECT addr FROM gold)
    GROUP BY 1
)

SELECT
    CAST(e.wallet AS VARCHAR) AS wallet,
    e.wallet IN (SELECT addr FROM gold) AS is_gold,
    g.label,
    e.days_active,
    e.n_txs,
    e.n_fills,
    e.n_tokens,
    e.n_to,
    ROUND(e.swap_share, 4) AS swap_share,
    ROUND(e.routed_share, 4) AS routed_share,
    ROUND(e.n_sell_legs * 1.0 / NULLIF(e.n_buy_legs, 0), 3) AS sell_buy_ratio,
    ROUND(e.med_buy_usd, 2) AS med_buy_usd,
    ROUND(e.usdg_share, 4) AS usdg_share,
    ROUND(e.weth_share, 4) AS weth_share,
    ROUND(e.native_share, 4) AS native_share,
    ROUND(e.other_share, 4) AS other_share,
    DATE_DIFF('hour', e.last_ts, CURRENT_TIMESTAMP) AS hours_since_last,
    COALESCE(ws.n_weeks_active, 0) AS n_weeks_active,
    ROUND(ds.med_daily_txs, 1) AS med_daily_txs,
    ROUND(ds.cv_daily_txs, 3) AS cv_daily_txs,
    ROUND(gs.med_tx_gap_s, 0) AS med_tx_gap_s,
    ROUND(gs.pct_gap_le_3s, 4) AS pct_gap_le_3s,
    ROUND(ssc.pct_same_second, 4) AS pct_same_second,
    ROUND(sp.med_tokens_per_buy_minute, 2) AS med_tokens_per_buy_minute,
    ROUND(sp.pct_minutes_3plus_tokens, 4) AS pct_minutes_3plus_tokens,
    COALESCE(ss.n_sessions, 0) AS n_sessions,
    COALESCE(ss.n_resolved, 0) AS n_resolved,
    COALESCE(ss.n_wins, 0) AS n_wins,
    ROUND(ss.n_wins * 1.0 / NULLIF(ss.n_resolved, 0), 4) AS wr_session,
    ROUND(ss.med_hold_s, 0) AS med_hold_s,
    ROUND(ss.pct_le_60s, 4) AS pct_le_60s,
    ROUND(ss.pct_le_300s, 4) AS pct_le_300s,
    ROUND(ss.session_pnl_usd, 0) AS session_pnl_usd,
    COALESCE(ts.n_token_pos, 0) AS n_token_pos,
    COALESCE(ts.rt80, 0) AS rt80,
    COALESCE(ts.tw80, 0) AS tw80,
    ROUND(ts.tw80 * 1.0 / NULLIF(ts.rt80, 0), 4) AS wr_token_r80,
    ROUND(ts.unresolved_cost_share, 4) AS unresolved_cost_share,
    COALESCE(cl.gold_same_second, 0) AS gold_same_second
FROM eligible e
LEFT JOIN gold        g   ON e.wallet = g.addr
LEFT JOIN gap_stats   gs  ON e.wallet = gs.wallet
LEFT JOIN same_sec    ssc ON e.wallet = ssc.wallet
LEFT JOIN spray       sp  ON e.wallet = sp.wallet
LEFT JOIN daily_stats ds  ON e.wallet = ds.wallet
LEFT JOIN week_stats  ws  ON e.wallet = ws.wallet
LEFT JOIN sess_stats  ss  ON e.wallet = ss.wallet
LEFT JOIN tok_stats   ts  ON e.wallet = ts.wallet
LEFT JOIN clone       cl  ON e.wallet = cl.wallet
WHERE
    e.wallet IN (SELECT addr FROM gold)
    OR (
        COALESCE(ss.n_resolved, 0) >= 200
        AND ss.med_hold_s BETWEEN 300 AND 9000
        AND COALESCE(ss.pct_le_60s, 1) <= 0.28
        AND COALESCE(ss.pct_le_300s, 1) <= 0.50
        AND COALESCE(ts.unresolved_cost_share, 1) <= 0.15
        AND COALESCE(gs.med_tx_gap_s, 0) >= 30
        AND COALESCE(gs.pct_gap_le_3s, 1) <= 0.12
        AND COALESCE(ssc.pct_same_second, 1) <= 0.08
        AND COALESCE(sp.pct_minutes_3plus_tokens, 1) <= 0.06
        AND COALESCE(sp.med_tokens_per_buy_minute, 9) <= 1.5
        AND COALESCE(cl.gold_same_second, 0) < 8
        AND COALESCE(ws.n_weeks_active, 0) >= 7
    )
ORDER BY
    CASE WHEN e.wallet IN (SELECT addr FROM gold) THEN 1 ELSE 0 END DESC,
    e.days_active DESC,
    e.n_tokens DESC
LIMIT 5000
