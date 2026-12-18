-- dune_rh_eoa_packs_14d.sql — Targeted Robinhood 14d EOA / Terminal-Router Multi-Clip Pack Discovery
--
-- Specifically targets 8e5b / b45a / 44b6 style packs while excluding private 0-ETH WETH-minting sniper contracts:
-- 1. Public/terminal routers only on dex.trades (tx_to used by >= 25 distinct wallets in 14d, or known terminal routers:
--    GMGN 0x65050a9b..., 0x190b452d..., Universal Router 0x88767899..., Proxy 0x6861639c..., 0x9689992f...)
--    PLUS all Pons v2 bonding curve buys/sells (robinhood.logs).
-- 2. Episode = wallet + token with quote_in >= $50 and at least 1 buy via a public router or Pons curve.
-- 3. Multi-clip execution: med_sells_per_tok >= 2 OR avg_sells_per_tok >= 1.8 OR med_buys_per_tok >= 2.
-- 4. Selectivity & quality: 2 to 35 tokens in 14d, >= 2 resolved, WR >= 60%, realized_pnl > 0.
-- 5. Co-buy graph: >= 2 shared tokens bought within <= 5 seconds of the same selective peer (pack_peers >= 1).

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

seeds AS (
    SELECT addr, seed_tag
    FROM (
        VALUES
            (0x8e5be88bc7b89db9b50722e04c459c78f83ee3eb, '8e5b_seed'),
            (0xb45a1d586ed2d2eb2882bff805df2d66bafd8af5, 'b45a_seed'),
            (0x44b64f1480e858a5b647b944adadb69c57fa5167, '44b6_seed'),
            (0xbd48b04d4754aff4c1125f32989670e928d39e81, 'bd48_roster'),
            (0x2176447cce2f6ae988dd255eae60cb5d41d88ad9, '2176_roster'),
            (0xc6dd11e2139be11c4224f2e295a9c77153da8614, 'c6dd_roster'),
            (0x38b48c3ac0e6fda58d50581823da4a579a8db633, '38b4_roster'),
            (0x4adde8971b93037ee279c3cbbbe66552d686f17f, '4add_roster'),
            (0x63c5a6442643e3251503d81a50fa0b1786169cd6, '63c5_roster'),
            (0x65cf4ed02cebbffcbbc0878762ebeb18070a39a5, '65cf_roster'),
            (0xaad3d0f43e150a1ee73ca97bd78785c86d1dabae, 'aad3_roster')
    ) AS t(addr, seed_tag)
),

launch AS (
    SELECT
        substring(topic2 FROM 13 FOR 20) AS curve,
        max(substring(topic1 FROM 13 FOR 20)) AS token,
        min(block_time) AS launch_ts
    FROM robinhood.logs
    WHERE contract_address = 0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e
      AND topic0 = 0x8d4aad4953d0ca700d468f3753aa14432d1b35b43ec6409f051fb6aa43a89607
      AND block_date >= DATE '2026-06-01'
    GROUP BY 1
),

-- Public / terminal routers on Robinhood dex.trades (>= 25 distinct users in 14d, or known bot routers)
public_routers AS (
    SELECT tx_to AS router, COUNT(DISTINCT tx_from) AS n_users
    FROM dex.trades
    WHERE blockchain = 'robinhood'
      AND block_month >= DATE_TRUNC('month', CURRENT_DATE - INTERVAL '14' DAY)
      AND block_time >= CURRENT_TIMESTAMP - INTERVAL '14' DAY
    GROUP BY 1
    HAVING COUNT(DISTINCT tx_from) >= 25
        OR tx_to IN (
            0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc,
            0x190b452d16e12e3beedd76a030ea991fe3856c33,
            0x8876789976decbfcbbbe364623c63652db8c0904,
            0x6861639c7b7e70021deb1786941afeb7659ddd45,
            0x9689992f5b5c09447f15906d8d11214944488341
        )
),

raw AS (
    SELECT
        t.tx_from AS wallet,
        t.tx_to AS router,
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
        'dex' AS src,
        CASE WHEN pr.router IS NOT NULL THEN 1 ELSE 0 END AS is_public_router
    FROM dex.trades t
    LEFT JOIN quotes qs ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb ON t.token_bought_address = qb.addr
    LEFT JOIN public_routers pr ON t.tx_to = pr.router
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= DATE_TRUNC('month', CURRENT_DATE - INTERVAL '14' DAY)
      AND t.block_time >= CURRENT_TIMESTAMP - INTERVAL '14' DAY
      AND (qs.bucket IS NULL OR qb.bucket IS NULL)
      AND lower(CAST(t.tx_from AS varchar)) NOT LIKE '0x4337%'
      AND lower(CAST(t.tx_from AS varchar)) NOT LIKE '0xd71212%'
      AND lower(CAST(t.tx_from AS varchar)) NOT LIKE '0xd71312%'
      AND lower(CAST(t.tx_from AS varchar)) NOT LIKE '0x000000%'
),

curve AS (
    SELECT
        c.tx_from AS wallet,
        c.contract_address AS router,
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
        'curve' AS src,
        1 AS is_public_router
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
          AND block_date >= DATE_TRUNC('day', CURRENT_TIMESTAMP - INTERVAL '15' DAY)
          AND block_time >= CURRENT_TIMESTAMP - INTERVAL '14' DAY
          AND length(data) >= 64
    ) c
    JOIN launch p ON c.contract_address = p.curve
    WHERE lower(CAST(c.tx_from AS varchar)) NOT LIKE '0x4337%'
      AND lower(CAST(c.tx_from AS varchar)) NOT LIKE '0xd71212%'
      AND lower(CAST(c.tx_from AS varchar)) NOT LIKE '0xd71312%'
      AND lower(CAST(c.tx_from AS varchar)) NOT LIKE '0x000000%'
      AND (
            CASE
                WHEN c.topic0 = 0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455 THEN c.word0
                ELSE c.word1
            END
          ) BETWEEN 0.0005 AND 5
),

tape AS (
    SELECT wallet, router, tx_hash, block_time, amount_usd, side, token, token_qty, quote_qty, quote_bucket, src, is_public_router FROM raw
    UNION ALL
    SELECT wallet, router, tx_hash, block_time, amount_usd, side, token, token_qty, quote_qty, quote_bucket, src, is_public_router FROM curve
),

legs AS (
    SELECT
        wallet,
        router,
        tx_hash,
        block_time,
        side,
        token,
        token_qty,
        quote_qty * usd_per_unit AS quote_usd,
        src,
        is_public_router
    FROM (
        SELECT
            wallet,
            router,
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
            is_public_router,
            MAX(CASE WHEN src = 'dex' THEN 1 ELSE 0 END)
                OVER (PARTITION BY tx_hash, token) AS has_dex
        FROM tape
    ) w
    WHERE side IN ('buy', 'sell')
      AND NOT (has_swap = 1 AND has_quote = 1)
      AND (src = 'dex' OR has_dex = 0)
      AND token IS NOT NULL
      AND token NOT IN (SELECT addr FROM quotes)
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
        COUNT(DISTINCT CASE WHEN side = 'buy' THEN tx_hash END) AS n_buy_txs,
        COUNT(DISTINCT CASE WHEN side = 'sell' THEN tx_hash END) AS n_sell_txs,
        MAX(CASE WHEN side = 'buy' AND is_public_router = 1 THEN 1 ELSE 0 END) AS has_public_buy,
        MAX(CASE WHEN side = 'buy' AND src = 'curve' THEN 1 ELSE 0 END) AS bought_on_curve,
        MAX_BY(
            CASE
                WHEN router = 0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc THEN 'GMGN_6505'
                WHEN router = 0x190b452d16e12e3beedd76a030ea991fe3856c33 THEN 'Bot_190b'
                WHEN router = 0x8876789976decbfcbbbe364623c63652db8c0904 THEN 'UnivRouter_8876'
                WHEN router = 0x6861639c7b7e70021deb1786941afeb7659ddd45 THEN 'Proxy_6861'
                WHEN router = 0x9689992f5b5c09447f15906d8d11214944488341 THEN 'Bot_9689'
                WHEN src = 'curve' THEN 'PonsCurve'
                ELSE SUBSTR(LOWER(CAST(router AS VARCHAR)), 1, 10)
            END,
            CASE WHEN side = 'sell' THEN quote_usd ELSE quote_usd * 0.5 END
        ) AS dom_router,
        SUM(CASE WHEN side = 'buy' THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy' THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out
    FROM legs
    GROUP BY 1, 2
),

eps AS (
    SELECT
        wallet,
        token,
        first_buy_ts,
        last_ts,
        n_buy_txs,
        n_sell_txs,
        has_public_buy,
        bought_on_curve,
        dom_router,
        quote_in,
        quote_out,
        quote_out - quote_in AS pnl,
        (quote_out > quote_in) AS win,
        date_diff('second', first_buy_ts, last_ts) AS hold_s,
        CASE
            WHEN qty_sold >= qty_bought * 0.8 THEN 'sold'
            WHEN date_diff('second', last_ts, CURRENT_TIMESTAMP) > 172800 THEN 'dead'
            ELSE 'open'
        END AS state
    FROM tok
    WHERE first_buy_ts IS NOT NULL
      AND quote_in >= 50
      AND qty_bought > 0
      AND has_public_buy = 1
),

wallet_stats AS (
    SELECT
        wallet,
        COUNT(*) AS total_tokens,
        COUNT(CASE WHEN state <> 'open' THEN 1 END) AS n_resolved,
        COUNT(CASE WHEN state = 'open' THEN 1 END) AS n_open,
        COUNT(CASE WHEN state = 'sold' THEN 1 END) AS n_sold,
        COUNT(CASE WHEN state <> 'open' AND win THEN 1 END) AS n_win,
        COUNT(CASE WHEN bought_on_curve = 1 THEN 1 END) AS curve_tokens,
        SUM(CASE WHEN state <> 'open' THEN pnl ELSE 0 END) AS realized_pnl,
        MAX(CASE WHEN state <> 'open' THEN pnl ELSE 0 END) AS best_pnl,
        approx_percentile(quote_in, 0.5) AS med_cost_usd,
        approx_percentile(CASE WHEN state = 'sold' THEN hold_s END, 0.5) AS med_hold_s,
        approx_percentile(n_buy_txs, 0.5) AS med_buys_per_tok,
        approx_percentile(n_sell_txs, 0.5) AS med_sells_per_tok,
        AVG(CAST(n_sell_txs AS DOUBLE)) AS avg_sells_per_tok,
        MAX_BY(dom_router, quote_in) AS primary_router,
        MAX(last_ts) AS last_ts
    FROM eps
    GROUP BY 1
),

-- Selective multi-clip EOA wallets (2 to 35 tokens in 14d, >=60% WR, green PnL, multi-clip entry/exit)
selective_eps AS (
    SELECT
        e.wallet,
        e.token,
        e.first_buy_ts,
        e.quote_in,
        e.pnl,
        e.win
    FROM eps e
    JOIN wallet_stats ws ON e.wallet = ws.wallet
    WHERE ws.total_tokens BETWEEN 2 AND 35
      AND ws.n_resolved >= 2
      AND ws.n_win * 1.0 / ws.n_resolved >= 0.60
      AND ws.realized_pnl > 0
      AND (
            ws.med_sells_per_tok >= 2
         OR ws.avg_sells_per_tok >= 1.8
         OR ws.med_buys_per_tok >= 2
      )
),

-- Pairwise synchronized co-buys within <= 5 seconds across >= 2 distinct tokens
pairs AS (
    SELECT
        a.wallet AS w1,
        b.wallet AS w2,
        COUNT(DISTINCT a.token) AS shared_sync_tokens,
        approx_percentile(ABS(date_diff('second', a.first_buy_ts, b.first_buy_ts)), 0.5) AS med_sync_dt_s,
        COUNT(DISTINCT CASE WHEN b.wallet IN (SELECT addr FROM seeds) THEN a.token END) AS shared_with_8e5b_seeds
    FROM selective_eps a
    JOIN selective_eps b
      ON a.token = b.token
     AND a.wallet <> b.wallet
     AND ABS(date_diff('second', a.first_buy_ts, b.first_buy_ts)) <= 5
    GROUP BY 1, 2
    HAVING COUNT(DISTINCT a.token) >= 2
),

pack_summary AS (
    SELECT
        w1 AS wallet,
        COUNT(DISTINCT w2) AS pack_peers,
        MAX(shared_sync_tokens) AS max_shared_with_peer,
        MAX(shared_with_8e5b_seeds) AS shared_with_8e5b,
        ARRAY_JOIN(
            SLICE(
                ARRAY_AGG(
                    SUBSTR(LOWER(CAST(w2 AS VARCHAR)), 1, 8) || '(' || CAST(shared_sync_tokens AS VARCHAR) || ')'
                    ORDER BY shared_sync_tokens DESC, w2
                ),
                1, 6
            ),
            ', '
        ) AS top_peers
    FROM pairs
    GROUP BY 1
)

SELECT
    LOWER(CAST(ws.wallet AS VARCHAR)) AS wallet,
    COALESCE(s.seed_tag, CASE WHEN ps.shared_with_8e5b >= 2 THEN '8e5b_pack' ELSE 'other_pack' END) AS pack_group,
    ws.primary_router,
    ps.pack_peers,
    ps.max_shared_with_peer,
    ps.shared_with_8e5b,
    ws.total_tokens,
    ws.curve_tokens,
    ws.n_resolved,
    ws.n_open,
    ROUND(ws.n_win * 1.0 / ws.n_resolved, 3) AS wr,
    ROUND(ws.realized_pnl, 0) AS realized_pnl_usd,
    ROUND(ws.realized_pnl - ws.best_pnl, 0) AS pnl_ex_best_usd,
    ROUND(ws.med_cost_usd, 0) AS med_cost_usd,
    ROUND(ws.med_hold_s / 60.0, 1) AS med_hold_min,
    ws.med_buys_per_tok,
    ws.med_sells_per_tok,
    ROUND(ws.avg_sells_per_tok, 1) AS avg_sells_per_tok,
    date_diff('hour', ws.last_ts, CURRENT_TIMESTAMP) AS hours_since_last,
    ps.top_peers
FROM pack_summary ps
JOIN wallet_stats ws ON ps.wallet = ws.wallet
LEFT JOIN seeds s ON ws.wallet = s.addr
WHERE ps.pack_peers >= 1
ORDER BY
    CASE WHEN ps.shared_with_8e5b >= 2 OR s.seed_tag IS NOT NULL THEN 0 ELSE 1 END,
    ps.max_shared_with_peer DESC,
    ws.realized_pnl DESC
LIMIT 200
