WITH fills AS (
    SELECT
        trader_id AS wallet,
        block_time,
        block_date,
        CASE WHEN token_sold_mint_address = 'So11111111111111111111111111111111111111112'
             THEN token_bought_mint_address ELSE token_sold_mint_address END AS mint,
        CASE WHEN token_sold_mint_address = 'So11111111111111111111111111111111111111112'
             THEN 1 ELSE 0 END AS is_buy,
        CASE WHEN token_sold_mint_address = 'So11111111111111111111111111111111111111112'
             THEN CAST(token_sold_amount_raw AS DOUBLE) / 1e9
             ELSE CAST(token_bought_amount_raw AS DOUBLE) / 1e9 END AS sol
    FROM dex_solana.trades
    WHERE block_date >= CURRENT_DATE - INTERVAL '{DAYS}' DAY
      AND block_time >= NOW() - INTERVAL '{DAYS}' DAY
      AND (token_sold_mint_address = 'So11111111111111111111111111111111111111112'
           OR token_bought_mint_address = 'So11111111111111111111111111111111111111112')
      AND token_sold_mint_address <> token_bought_mint_address
      AND token_sold_mint_address NOT IN ('EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v','Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB')
      AND token_bought_mint_address NOT IN ('EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v','Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB')
      AND token_sold_amount_raw > 0
      AND token_bought_amount_raw > 0
),
with_first AS (
    SELECT *,
        MIN(CASE WHEN is_buy = 1 THEN block_time END) OVER (PARTITION BY wallet, mint) AS first_buy
    FROM fills
),
per_token AS (
    SELECT
        wallet,
        mint,
        SUM(CASE WHEN is_buy = 1 THEN sol END) AS spent,
        SUM(CASE WHEN is_buy = 0 AND block_time >= first_buy THEN sol END) AS earned,
        SUM(is_buy) AS buys,
        SUM(CASE WHEN is_buy = 0 AND block_time >= first_buy THEN 1 ELSE 0 END) AS sells,
        MIN(first_buy) AS first_buy,
        MAX(CASE WHEN is_buy = 0 AND block_time >= first_buy THEN block_time END) AS last_sell,
        MIN(CASE WHEN is_buy = 1 THEN block_date END) AS buy_day
    FROM with_first
    WHERE first_buy IS NOT NULL
    GROUP BY wallet, mint
),
scored AS (
    SELECT
        wallet,
        spent,
        earned,
        buys,
        buy_day,
        sells > 0 AS closed,
        CASE WHEN sells > 0 THEN date_diff('second', first_buy, last_sell) END AS hold_s,
        CASE WHEN sells > 0 AND earned > spent THEN 1 ELSE 0 END AS win
    FROM per_token
),
wallet_level AS (
    SELECT
        wallet,
        COUNT(*) AS tokens,
        SUM(CASE WHEN closed THEN 1 ELSE 0 END) AS closed_tokens,
        SUM(win) AS wins,
        SUM(buys) AS buys,
        SUM(spent) AS spent,
        SUM(CASE WHEN closed THEN earned ELSE 0 END) AS earned,
        SUM(CASE WHEN closed THEN earned - spent ELSE 0 END) AS net_closed,
        COUNT(DISTINCT buy_day) AS active_days,
        approx_percentile(hold_s, 0.5) AS median_hold_s,
        AVG(CASE WHEN closed AND hold_s < 60 THEN CAST(1 AS DOUBLE) WHEN closed THEN CAST(0 AS DOUBLE) END) AS share_under_60s
    FROM scored
    GROUP BY wallet
)
SELECT
    wallet,
    tokens,
    closed_tokens,
    tokens - closed_tokens AS open_tokens,
    wins,
    ROUND(100.0 * wins / NULLIF(closed_tokens, 0), 1) AS wr_closed,
    ROUND(100.0 * wins / tokens, 1) AS wr_all,
    CAST(median_hold_s AS BIGINT) AS median_hold_s,
    ROUND(100.0 * share_under_60s, 1) AS pct_under_60s,
    active_days,
    buys,
    ROUND(spent, 2) AS spent_sol,
    ROUND(earned, 2) AS earned_sol,
    ROUND(net_closed, 2) AS net_closed_sol
FROM wallet_level
WHERE closed_tokens >= {MIN_CLOSED}
  AND active_days >= {MIN_ACTIVE}
  AND spent >= 5
  AND net_closed > 0
  AND buys <= {MAX_BUYS}
  AND 100.0 * wins / closed_tokens >= {MIN_WR}
  AND share_under_60s <= 0.25
  AND median_hold_s BETWEEN 180 AND 21600
  AND (tokens - closed_tokens) * 1.0 / tokens <= 0.35
ORDER BY wr_all DESC, net_closed_sol DESC
LIMIT 1000
