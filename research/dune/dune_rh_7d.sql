-- dune_rh_7d.sql — Robinhood wallets, last 7 days.
--
-- dex.trades is referenced once (one month partition). Quote USD is the
-- 7-day volume-weighted price of USDG / WETH / native, computed in that
-- same pass. Episode = wallet + token. Dust under $100 quote-in ignored.
-- Counted when sold (>= 80% of qty) or silent for 72h. Younger opens stay
-- out of the win rate. Pass: >= 3 resolved, win rate >= 60%, net green,
-- still green with the best token removed, last trade inside 72h.
-- Lane week >= 8 resolved; thin = 3–7. Cost basis is buys inside this
-- window only.
--
-- Infra cut on the tape: drop mined fleets (0x4337, 0xd71212, 0xd71312,
-- 0x000000) and the cloned book (30+ open bags and a median hold of
-- 70h or more). Lifetime nonce >= 10k is applied after the pull.
--
-- Pad cut: an episode counts only if the token was launched by the Pons v2
-- factory 0x7ed598bc… (TokenLaunched topic1). Curve-phase and graduated
-- tokens both count. Self-deploys and other pads do not.
--
-- Curve fills are not in dex.trades. Buy 0xec36bf57… and sell 0x8113d738…
-- fire on the per-token curve. The topic names whoever called the curve
-- (the wallet, or Axiom / another executor). The trader is tx_from.
-- Token comes from the factory launch (topic2 = curve). A dex row for the
-- same tx and token wins, so a pool fill is not counted twice. Curve quotes
-- above 5 ETH are virtual reserves, not the trader's clip, and are dropped.

WITH
quotes AS (
    SELECT addr, bucket
    FROM (
        VALUES
            (0x5fc5360d0400a0fd4f2af552add042d716f1d168, 'usdg'),
            (0x0bd7d308f8e1639fab988df18a8011f41eacad73, 'weth'),
            (0x0000000000000000000000000000000000000000, 'native')
    ) AS t(addr, bucket)
),

labels AS (
    SELECT addr, label
    FROM (
        VALUES
            (0xbe4eba417999c7269c6d631eaef82ad3f2bcdd9e, 'be4eba'),
            (0x2a16e2aaa49774d4446b1b5732872cf932396b00, '2a16'),
            (0x547dd6e4b0296446837d15776e1d9318ba20824f, '547dd6'),
            (0x3a1345bc81e8479438234826f52e885f6817e4ef, '3a13'),
            (0x652c7044fc27da2cec992c9df4cdc69af35d6df0, 'invert_652c'),
            (0x404becc9d4d49a19a88678f3c331215d87a7b274, 'wash'),
            (0x5fefc46c03a5da7ee038edabf68ba8ac6d9e1b94, 'wash'),
            (0xd011f2727f75c1e5f23e5bc31126fda87d8c79b0, 'wash'),
            (0x5dfd82993091804e27be53daf13955cf947f86ff, 'wash'),
            (0xc5332d57f75fe882fa4f89618d3b2244a1c6f0bc, 'not_profit'),
            (0x297b7c07eb52df1c5fb97fe6b145e3d7ed6d4535, 'not_profit'),
            (0x9c4d5bd19f9acfe75610860b17cf7471b7ce462a, 'legit'),
            (0x47ed9304335f9e077a6e11b808b0dbbd76dd0006, 'legit'),
            (0x33e0dc7265f989fd942106c481d9c9b08fe7be13, 'curve_exit'),
            (0x597f4c24e785c14b6159a046a95094845fe437c1, 'axiom')
    ) AS t(addr, label)
),

launch AS (
    SELECT
        substring(topic2 FROM 13 FOR 20) AS curve,
        max(substring(topic1 FROM 13 FOR 20)) AS token
    FROM robinhood.logs
    WHERE contract_address = 0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e
      AND topic0 = 0x8d4aad4953d0ca700d468f3753aa14432d1b35b43ec6409f051fb6aa43a89607
      AND block_date >= DATE '2026-06-01'
    GROUP BY 1
),

pons AS (
    SELECT DISTINCT token
    FROM launch
),

raw AS (
    SELECT
        t.tx_from AS wallet,
        t.tx_hash,
        t.block_time,
        t.amount_usd,
        CASE
            WHEN qs.bucket IS NOT NULL AND qb.bucket IS NULL THEN 'buy'
            WHEN qs.bucket IS NULL AND qb.bucket IS NOT NULL THEN 'sell'
            WHEN qs.bucket IS NULL AND qb.bucket IS NULL THEN 'swap'
        END AS side,
        CASE
            WHEN qs.bucket IS NOT NULL AND qb.bucket IS NULL THEN t.token_bought_address
            WHEN qs.bucket IS NULL AND qb.bucket IS NOT NULL THEN t.token_sold_address
        END AS token,
        CASE
            WHEN qs.bucket IS NOT NULL AND qb.bucket IS NULL THEN t.token_bought_amount
            WHEN qs.bucket IS NULL AND qb.bucket IS NOT NULL THEN t.token_sold_amount
        END AS token_qty,
        CASE
            WHEN qs.bucket IS NOT NULL AND qb.bucket IS NULL THEN t.token_sold_amount
            WHEN qs.bucket IS NULL AND qb.bucket IS NOT NULL THEN t.token_bought_amount
        END AS quote_qty,
        CASE
            WHEN qs.bucket IS NOT NULL AND qb.bucket IS NULL THEN qs.bucket
            WHEN qs.bucket IS NULL AND qb.bucket IS NOT NULL THEN qb.bucket
        END AS quote_bucket,
        'dex' AS src
    FROM dex.trades t
    LEFT JOIN quotes qs ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb ON t.token_bought_address = qb.addr
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= DATE_TRUNC('month', CURRENT_DATE - INTERVAL '7' DAY)
      AND t.block_time >= CURRENT_TIMESTAMP - INTERVAL '7' DAY
      AND (qs.bucket IS NULL OR qb.bucket IS NULL)
      AND lower(CAST(t.tx_from AS varchar)) NOT LIKE '0x4337%'
      AND lower(CAST(t.tx_from AS varchar)) NOT LIKE '0xd71212%'
      AND lower(CAST(t.tx_from AS varchar)) NOT LIKE '0xd71312%'
      AND lower(CAST(t.tx_from AS varchar)) NOT LIKE '0x000000%'
),

-- Buy: word0 = ETH in, word1 = tokens out. Sell: word0 = tokens in, word1 = ETH out.
curve AS (
    SELECT
        c.tx_from AS wallet,
        c.tx_hash,
        c.block_time,
        CAST(NULL AS DOUBLE) AS amount_usd,
        CASE
            WHEN c.topic0 = 0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455 THEN 'buy'
            ELSE 'sell'
        END AS side,
        p.token,
        CAST(
            CASE
                WHEN c.topic0 = 0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455 THEN c.word1
                ELSE c.word0
            END AS DOUBLE
        ) AS token_qty,
        CAST(
            CASE
                WHEN c.topic0 = 0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455 THEN c.word0
                ELSE c.word1
            END AS DOUBLE
        ) AS quote_qty,
        'native' AS quote_bucket,
        'curve' AS src
    FROM (
        SELECT
            tx_from,
            tx_hash,
            block_time,
            contract_address,
            topic0,
            (
                CAST(from_big_endian_64(substring(data FROM 17 FOR 8)) AS DOUBLE)
                    * 18446744073709551616e0
                + CAST(from_big_endian_64(substring(data FROM 25 FOR 8)) AS DOUBLE)
            ) / 1e18 AS word0,
            (
                CAST(from_big_endian_64(substring(data FROM 49 FOR 8)) AS DOUBLE)
                    * 18446744073709551616e0
                + CAST(from_big_endian_64(substring(data FROM 57 FOR 8)) AS DOUBLE)
            ) / 1e18 AS word1
        FROM robinhood.logs
        WHERE topic0 IN (
                0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455,
                0x8113d738abdcb6b38357e9d53a54a7157861a09031b453651f0fe7fe151f59df
              )
          AND block_date >= DATE_TRUNC('day', CURRENT_TIMESTAMP - INTERVAL '8' DAY)
          AND block_time >= CURRENT_TIMESTAMP - INTERVAL '7' DAY
          AND length(data) >= 64
    ) c
    JOIN launch p ON c.contract_address = p.curve
    WHERE lower(CAST(c.tx_from AS varchar)) NOT LIKE '0x4337%'
      AND lower(CAST(c.tx_from AS varchar)) NOT LIKE '0xd71212%'
      AND lower(CAST(c.tx_from AS varchar)) NOT LIKE '0xd71312%'
      AND lower(CAST(c.tx_from AS varchar)) NOT LIKE '0x000000%'
      -- Virtual-reserve prints (thousands of ETH) are not the clip.
      -- Real curve clips on this tape are well under 5 ETH.
      AND (
            CASE
                WHEN c.topic0 = 0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455 THEN c.word0
                ELSE c.word1
            END
          ) BETWEEN 0.00001 AND 5
),

tape AS (
    SELECT
        wallet, tx_hash, block_time, amount_usd, side, token, token_qty, quote_qty, quote_bucket, src
    FROM raw
    UNION ALL
    SELECT
        wallet, tx_hash, block_time, amount_usd, side, token, token_qty, quote_qty, quote_bucket, src
    FROM curve
),

legs AS (
    SELECT
        wallet,
        block_time,
        side,
        token,
        token_qty,
        quote_qty * usd_per_unit AS quote_usd,
        bitwise_left_shift(
            CAST(1 AS bigint),
            CAST(LEAST(14, GREATEST(0, date_diff(
                'day',
                DATE_TRUNC('day', CURRENT_TIMESTAMP - INTERVAL '7' DAY),
                block_time
            ))) AS integer)
        ) AS day_bit
    FROM (
        SELECT
            wallet,
            tx_hash,
            block_time,
            side,
            token,
            token_qty,
            quote_qty,
            SUM(CASE WHEN amount_usd > 0 AND quote_qty > 0 THEN amount_usd ELSE 0 END)
                OVER (PARTITION BY quote_bucket)
            / NULLIF(
                SUM(CASE WHEN amount_usd > 0 AND quote_qty > 0 THEN quote_qty ELSE 0 END)
                    OVER (PARTITION BY quote_bucket),
                0
            ) AS usd_per_unit,
            MAX(CASE WHEN side = 'swap' THEN 1 ELSE 0 END)
                OVER (PARTITION BY wallet, tx_hash) AS has_swap,
            MAX(CASE WHEN side IN ('buy', 'sell') THEN 1 ELSE 0 END)
                OVER (PARTITION BY wallet, tx_hash) AS has_quote,
            src,
            MAX(CASE WHEN src = 'dex' THEN 1 ELSE 0 END)
                OVER (PARTITION BY tx_hash, token) AS has_dex
        FROM tape
    ) w
    WHERE side IN ('buy', 'sell')
      AND NOT (has_swap = 1 AND has_quote = 1)
      AND (src = 'dex' OR has_dex = 0)
      AND token IS NOT NULL
      AND token_qty > 0
      AND quote_qty > 0
      AND usd_per_unit > 0
),

tok AS (
    SELECT
        wallet,
        token,
        MIN(CASE WHEN side = 'buy' THEN block_time END) AS first_buy_ts,
        MAX(block_time) AS last_ts,
        bitwise_or_agg(day_bit) AS day_mask,
        SUM(CASE WHEN side = 'buy' THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy' THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out
    FROM legs
    WHERE token IN (SELECT token FROM pons)
    GROUP BY 1, 2
),

eps AS (
    SELECT
        wallet,
        day_mask,
        last_ts,
        quote_in,
        quote_out - quote_in AS pnl,
        (quote_out > quote_in) AS win,
        date_diff('second', first_buy_ts, last_ts) AS hold_s,
        CASE
            WHEN qty_sold >= qty_bought * 0.8 THEN 'sold'
            WHEN date_diff('second', last_ts, CURRENT_TIMESTAMP) > 259200 THEN 'dead'
            ELSE 'open'
        END AS state
    FROM tok
    WHERE first_buy_ts IS NOT NULL
      AND quote_in >= 100
      AND qty_bought > 0
),

agg AS (
    SELECT
        wallet,
        COUNT(CASE WHEN state <> 'open' THEN 1 END) AS n_resolved,
        COUNT(CASE WHEN state = 'open' THEN 1 END) AS n_open,
        COUNT(CASE WHEN state = 'sold' THEN 1 END) AS n_sold,
        COUNT(CASE WHEN state = 'dead' THEN 1 END) AS n_dead,
        COUNT(CASE WHEN state <> 'open' AND win THEN 1 END) AS n_win,
        SUM(CASE WHEN state <> 'open' THEN pnl END) AS pnl,
        MAX(CASE WHEN state <> 'open' THEN pnl END) AS best_pnl,
        approx_percentile(CASE WHEN state <> 'open' THEN quote_in END, 0.5) AS med_cost,
        approx_percentile(CASE WHEN state = 'sold' THEN hold_s END, 0.5) AS med_hold_s,
        (
            CASE WHEN bitwise_and(bitwise_or_agg(day_mask), CAST(1 AS bigint)) <> 0 THEN 1 ELSE 0 END
          + CASE WHEN bitwise_and(bitwise_or_agg(day_mask), CAST(2 AS bigint)) <> 0 THEN 1 ELSE 0 END
          + CASE WHEN bitwise_and(bitwise_or_agg(day_mask), CAST(4 AS bigint)) <> 0 THEN 1 ELSE 0 END
          + CASE WHEN bitwise_and(bitwise_or_agg(day_mask), CAST(8 AS bigint)) <> 0 THEN 1 ELSE 0 END
          + CASE WHEN bitwise_and(bitwise_or_agg(day_mask), CAST(16 AS bigint)) <> 0 THEN 1 ELSE 0 END
          + CASE WHEN bitwise_and(bitwise_or_agg(day_mask), CAST(32 AS bigint)) <> 0 THEN 1 ELSE 0 END
          + CASE WHEN bitwise_and(bitwise_or_agg(day_mask), CAST(64 AS bigint)) <> 0 THEN 1 ELSE 0 END
          + CASE WHEN bitwise_and(bitwise_or_agg(day_mask), CAST(128 AS bigint)) <> 0 THEN 1 ELSE 0 END
        ) AS days_active,
        MAX(last_ts) AS last_ts
    FROM eps
    GROUP BY 1
)

SELECT
    CAST(a.wallet AS varchar) AS wallet,
    l.label,
    CASE WHEN a.n_resolved >= 8 THEN 'week' ELSE 'thin' END AS lane,
    a.n_resolved,
    a.n_sold,
    a.n_dead,
    a.n_open,
    ROUND(a.n_win * 1.0 / a.n_resolved, 3) AS wr,
    ROUND(a.pnl, 0) AS pnl,
    ROUND(a.pnl - a.best_pnl, 0) AS pnl_ex_best,
    ROUND(a.med_cost, 0) AS med_cost_usd,
    ROUND(a.med_hold_s / 3600.0, 1) AS med_hold_h,
    a.days_active,
    date_diff('hour', a.last_ts, CURRENT_TIMESTAMP) AS hours_since_last
FROM agg a
LEFT JOIN labels l ON a.wallet = l.addr
WHERE a.n_resolved >= 3
  AND a.n_win * 1.0 / a.n_resolved >= 0.60
  AND a.pnl > 0
  AND a.pnl - a.best_pnl > 0
  AND date_diff('hour', a.last_ts, CURRENT_TIMESTAMP) <= 72
  AND NOT (
        a.n_open >= 30
        AND COALESCE(a.med_hold_s, 0) >= 252000
      )
ORDER BY a.pnl - a.best_pnl DESC
LIMIT 4000
