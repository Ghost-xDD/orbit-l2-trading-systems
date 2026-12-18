WITH quotes AS (
    SELECT address FROM (VALUES
        ('So11111111111111111111111111111111111111112'),
        ('EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v'),
        ('Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB'),
        ('J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn'),
        ('mSoLzYCxHdYgdzU16g5QSh3i5K3z3KZK7ytfqcJm7So'),
        ('bSo13r4TkiE4KumL71LsHTPpL2euBYLFx6h9HP3piy1'),
        ('jupSoLaHXQiZZTSfEWMTRRgpnyFm8f6sZdosWBjx93v'),
        ('USD1ttGY1N17NEEHLmELoaybftRBUSErhqYiQzvEmuB')
    ) AS t(address)
),
raw_trades AS (
    SELECT
        trader_id AS wallet,
        tx_id,
        block_time,
        block_date,
        amount_usd,
        project,
        trade_source,
        token_bought_mint_address AS bought_mint,
        token_sold_mint_address AS sold_mint,
        token_bought_amount AS bought_qty,
        token_sold_amount AS sold_qty,
        token_bought_mint_address IN (SELECT address FROM quotes) AS bought_is_quote,
        token_sold_mint_address IN (SELECT address FROM quotes) AS sold_is_quote
    FROM dex_solana.trades
    WHERE block_date >= CURRENT_DATE - INTERVAL '14' DAY
      AND block_time >= NOW() - INTERVAL '14' DAY
      AND amount_usd > 0
      AND token_bought_mint_address <> token_sold_mint_address
),
tx_stats AS (
    SELECT
        wallet,
        COUNT(DISTINCT tx_id) AS total_txs,
        COUNT(DISTINCT block_date) AS active_days,
        COUNT(DISTINCT CASE WHEN trade_source = '6Vo3245eszAb5wuqEMw8mGdbfRUdKbHhDHP5LcaGuTAB' THEN tx_id END) AS pump_app_txs,
        COUNT(DISTINCT CASE WHEN trade_source = '6Vo3245eszAb5wuqEMw8mGdbfRUdKbHhDHP5LcaGuTAB' OR project IN ('pumpdotfun', 'pumpswap') THEN tx_id END) AS pump_eco_txs,
        100.0 * SUM(CASE WHEN project = 'pumpdotfun' THEN amount_usd ELSE 0 END) / NULLIF(SUM(amount_usd), 0) AS curve_vol_pct
    FROM raw_trades
    GROUP BY 1
    HAVING COUNT(DISTINCT block_date) >= 8
       AND COUNT(DISTINCT tx_id) BETWEEN 25 AND 3000
       AND (
           wallet = '8FE8iX3cgrc5x6eXgar2YJ7EAhASk4ymcbRh5oe1W65A'
           OR 100.0 * SUM(CASE WHEN project = 'pumpdotfun' THEN amount_usd ELSE 0 END) / NULLIF(SUM(amount_usd), 0) <= 35.0
       )
),
legs AS (
    SELECT
        r.wallet, r.tx_id, r.block_time, r.block_date, r.amount_usd,
        r.bought_mint AS mint, 1 AS is_buy, r.bought_qty AS qty
    FROM raw_trades r
    JOIN tx_stats ts ON r.wallet = ts.wallet
    WHERE NOT r.bought_is_quote AND r.bought_qty > 0
    UNION ALL
    SELECT
        r.wallet, r.tx_id, r.block_time, r.block_date, r.amount_usd,
        r.sold_mint AS mint, 0 AS is_buy, r.sold_qty AS qty
    FROM raw_trades r
    JOIN tx_stats ts ON r.wallet = ts.wallet
    WHERE NOT r.sold_is_quote AND r.sold_qty > 0
),
tx_mint_hop AS (
    SELECT wallet, tx_id, mint
    FROM legs
    GROUP BY 1, 2, 3
    HAVING MAX(is_buy) = 1 AND MIN(is_buy) = 0
),
clean_legs AS (
    SELECT l.*
    FROM legs l
    LEFT JOIN tx_mint_hop h
      ON l.wallet = h.wallet AND l.tx_id = h.tx_id AND l.mint = h.mint
    WHERE h.mint IS NULL
),
leg_stats AS (
    SELECT
        wallet,
        approx_percentile(CASE WHEN is_buy = 1 THEN amount_usd END, 0.5) AS med_buy_usd,
        approx_percentile(CASE WHEN is_buy = 1 AND qty > 1000 THEN (amount_usd / qty) * 1e9 END, 0.5) AS med_entry_fdv_usd,
        approx_percentile(CASE WHEN is_buy = 1 AND qty > 1000 THEN (amount_usd / qty) * 1e9 END, 0.75) AS p75_entry_fdv_usd
    FROM clean_legs
    GROUP BY 1
),
with_first AS (
    SELECT *,
        MIN(CASE WHEN is_buy = 1 THEN block_time END) OVER (PARTITION BY wallet, mint) AS first_buy
    FROM clean_legs
),
per_token AS (
    SELECT
        wallet,
        mint,
        SUM(CASE WHEN is_buy = 1 THEN amount_usd ELSE 0 END) AS spent_usd,
        SUM(CASE WHEN is_buy = 0 AND block_time >= first_buy THEN amount_usd ELSE 0 END) AS earned_usd,
        SUM(CASE WHEN is_buy = 1 THEN qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN is_buy = 0 AND block_time >= first_buy THEN qty ELSE 0 END) AS qty_sold,
        SUM(is_buy) AS buys,
        SUM(CASE WHEN is_buy = 0 AND block_time >= first_buy THEN 1 ELSE 0 END) AS sells,
        MIN(first_buy) AS first_buy,
        MAX(CASE WHEN is_buy = 0 AND block_time >= first_buy THEN block_time END) AS last_sell,
        MAX(CASE WHEN is_buy = 0 AND block_time >= first_buy THEN block_date END) AS close_day
    FROM with_first
    WHERE first_buy IS NOT NULL
    GROUP BY 1, 2
),
scored_tokens AS (
    SELECT
        wallet,
        mint,
        spent_usd,
        earned_usd,
        buys,
        close_day,
        (sells > 0 AND (qty_sold / NULLIF(qty_bought, 0) >= 0.70 OR earned_usd >= spent_usd * 0.50)) AS closed,
        CASE WHEN sells > 0 THEN date_diff('second', first_buy, last_sell) END AS hold_s,
        CASE WHEN sells > 0 AND (qty_sold / NULLIF(qty_bought, 0) >= 0.70 OR earned_usd >= spent_usd * 0.50) AND earned_usd > spent_usd THEN 1 ELSE 0 END AS win
    FROM per_token
    WHERE spent_usd > 0
),
daily_pnl AS (
    SELECT
        wallet,
        close_day AS day,
        SUM(earned_usd - spent_usd) AS day_net_usd
    FROM scored_tokens
    WHERE closed AND close_day IS NOT NULL
    GROUP BY 1, 2
),
day_stats AS (
    SELECT
        wallet,
        COUNT(*) AS pnl_days,
        SUM(CASE WHEN day_net_usd > 0 THEN 1 ELSE 0 END) AS green_days,
        MIN(day_net_usd) AS worst_day_usd,
        approx_percentile(day_net_usd, 0.5) AS med_day_usd,
        SUM(CASE WHEN day >= CURRENT_DATE - INTERVAL '7' DAY THEN day_net_usd ELSE 0 END) AS net_7d_usd
    FROM daily_pnl
    GROUP BY 1
),
tok_stats AS (
    SELECT
        wallet,
        COUNT(*) AS tokens,
        SUM(CASE WHEN closed THEN 1 ELSE 0 END) AS closed_tokens,
        SUM(win) AS wins,
        SUM(buys) AS buys,
        SUM(spent_usd) AS spent_usd,
        approx_percentile(spent_usd, 0.5) AS med_token_spent_usd,
        AVG(CASE WHEN win = 1 THEN earned_usd - spent_usd END) AS avg_win_usd,
        approx_percentile(CASE WHEN closed AND spent_usd >= 100 THEN earned_usd / NULLIF(spent_usd, 0) END, 0.9) AS p90_token_mult,
        SUM(CASE WHEN closed THEN earned_usd - spent_usd ELSE 0 END) AS net_14d_usd,
        SUM(CASE WHEN NOT closed THEN spent_usd ELSE 0 END) / NULLIF(SUM(spent_usd), 0) AS unresolved_cost_share,
        approx_percentile(CASE WHEN closed THEN hold_s END, 0.5) AS median_hold_s,
        approx_percentile(CASE WHEN win = 1 THEN hold_s END, 0.5) AS med_win_hold_s,
        AVG(CASE WHEN closed AND hold_s < 60 THEN CAST(1 AS DOUBLE) WHEN closed THEN CAST(0 AS DOUBLE) END) AS share_under_60s
    FROM scored_tokens
    GROUP BY 1
)
SELECT
    t.wallet,
    t.wallet = '8FE8iX3cgrc5x6eXgar2YJ7EAhASk4ymcbRh5oe1W65A' AS is_ref,
    tx.active_days,
    d.pnl_days,
    d.green_days,
    ROUND(100.0 * d.green_days / NULLIF(d.pnl_days, 0), 1) AS pct_green_days,
    t.tokens,
    t.closed_tokens,
    t.wins,
    ROUND(100.0 * t.wins / NULLIF(t.closed_tokens, 0), 1) AS wr_closed,
    ROUND(100.0 * t.wins / NULLIF(t.tokens, 0), 1) AS wr_all,
    CAST(t.median_hold_s AS BIGINT) AS median_hold_s,
    CAST(t.med_win_hold_s AS BIGINT) AS med_win_hold_s,
    ROUND(100.0 * t.share_under_60s, 1) AS pct_under_60s,
    ROUND(t.net_14d_usd, 0) AS net_14d_usd,
    ROUND(d.net_7d_usd, 0) AS net_7d_usd,
    ROUND(d.worst_day_usd, 0) AS worst_day_usd,
    ROUND(d.med_day_usd, 0) AS med_day_usd,
    ROUND(l.med_buy_usd, 0) AS med_buy_usd,
    ROUND(t.med_token_spent_usd, 0) AS med_token_spent_usd,
    ROUND(t.avg_win_usd, 0) AS avg_win_usd,
    ROUND(t.p90_token_mult, 2) AS p90_token_mult,
    ROUND(l.med_entry_fdv_usd, 0) AS med_entry_fdv_usd,
    ROUND(l.p75_entry_fdv_usd, 0) AS p75_entry_fdv_usd,
    ROUND(100.0 - COALESCE(tx.curve_vol_pct, 0), 1) AS grad_amm_pct,
    ROUND(COALESCE(tx.curve_vol_pct, 0), 1) AS curve_vol_pct,
    ROUND(100.0 * COALESCE(t.unresolved_cost_share, 0), 1) AS unresolved_pct,
    ROUND(100.0 * tx.pump_app_txs / NULLIF(tx.total_txs, 0), 1) AS pump_app_pct,
    ROUND(100.0 * tx.pump_eco_txs / NULLIF(tx.total_txs, 0), 1) AS pump_eco_pct,
    tx.total_txs,
    t.buys
FROM tok_stats t
JOIN day_stats d ON t.wallet = d.wallet
JOIN tx_stats tx ON t.wallet = tx.wallet
JOIN leg_stats l ON t.wallet = l.wallet
WHERE t.wallet = '8FE8iX3cgrc5x6eXgar2YJ7EAhASk4ymcbRh5oe1W65A'
   OR (
        d.pnl_days >= 7
        AND 100.0 * d.green_days / NULLIF(d.pnl_days, 0) >= 65.0
        AND t.closed_tokens BETWEEN 12 AND 350
        AND t.buys <= 1800
        AND 100.0 * t.wins / NULLIF(t.closed_tokens, 0) BETWEEN 28.0 AND 82.0
        AND t.median_hold_s BETWEEN 240 AND 86400
        AND COALESCE(t.med_win_hold_s, 0) >= 240
        AND 100.0 * t.share_under_60s <= 20.0
        AND t.net_14d_usd >= 4000
        AND d.net_7d_usd > 0
        AND COALESCE(t.unresolved_cost_share, 0) <= 0.30
        AND l.med_buy_usd >= 100
        AND t.med_token_spent_usd >= 200
        AND COALESCE(t.avg_win_usd, 0) >= 200
        AND COALESCE(t.p90_token_mult, 0) >= 1.55
        AND COALESCE(l.med_entry_fdv_usd, 0) BETWEEN 22000 AND 50000000
        AND COALESCE(l.p75_entry_fdv_usd, 0) >= 60000
        AND COALESCE(tx.curve_vol_pct, 0) <= 35.0
   )
ORDER BY
    CASE WHEN t.wallet = '8FE8iX3cgrc5x6eXgar2YJ7EAhASk4ymcbRh5oe1W65A' THEN 1 ELSE 0 END DESC,
    CASE WHEN tx.pump_app_txs > 0 THEN 1 ELSE 0 END DESC,
    t.net_14d_usd DESC
LIMIT 250
