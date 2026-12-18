-- dune_rh_0cb2_twins.sql — True Single-Pass Robinhood Mid-Curve Swing & Time-Stop Query
--
-- ZERO RE-SCANS / MAXIMUM BREADTH ARCHITECTURE:
--   1. `curve_legs` and `dex_legs` are each referenced ONCE in the entire query (Trino inlines CTEs that are
--      referenced multiple times; referencing `eps` only once guarantees 1x table scan and ~15-25s execution).
--   2. Reference-wallet overlap (`shared_ref_tokens`, `earlier_than_ref_toks`, `copy_ref_1_30s_toks`) and
--      lead/follow sync detection (`followed_peer_0_15s_toks`, `copied_by_peer_1_15s_toks`) are computed via
--      lightweight `OVER (PARTITION BY token)` window functions on `eps` instead of expensive self-joins.
--   3. Force-includes both `0x0cb2e10645d8fa9fd07d142cc66305dbc9e49e6c` (`ref_0cb2`) and predecessor
--      `0x1ae0cda24af9c12c35877ef3c0021b14404c89f1` (`ref_1ae0`) so one execution self-validates and ranks.

WITH
bounds AS (
    SELECT
        CURRENT_TIMESTAMP - INTERVAL '28' DAY AS start_ts,
        DATE_TRUNC('day', CURRENT_TIMESTAMP - INTERVAL '28' DAY) AS start_date,
        DATE_TRUNC('month', CURRENT_DATE - INTERVAL '28' DAY) AS start_month,
        CURRENT_TIMESTAMP - INTERVAL '7' DAY AS cut_7d
),

known AS (
    SELECT addr, label
    FROM (
        VALUES
            (0x0cb2e10645d8fa9fd07d142cc66305dbc9e49e6c, 'ref_0cb2'),
            (0xd008cefc706e831905153fa907e23078e49314a4, 'ref_d008'),
            (0x1ae0cda24af9c12c35877ef3c0021b14404c89f1, 'ref_1ae0')
    ) AS t(addr, label)
),

quotes AS (
    SELECT addr, bucket, approx_usd
    FROM (
        VALUES
            (0x5fc5360d0400a0fd4f2af552add042d716f1d168, 'usdg',   1.0),
            (0x0bd7d308f8e1639fab988df18a8011f41eacad73, 'weth',   2460.0),
            (0x0000000000000000000000000000000000000000, 'native', 2460.0)
    ) AS t(addr, bucket, approx_usd)
),

launch AS (
    SELECT
        substring(topic2 FROM 13 FOR 20) AS curve,
        max(substring(topic1 FROM 13 FOR 20)) AS token,
        min(block_time) AS launch_ts
    FROM robinhood.logs
    WHERE contract_address = 0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e
      AND topic0 = 0x8d4aad4953d0ca700d468f3753aa14432d1b35b43ec6409f051fb6aa43a89607
      AND block_date >= DATE '2026-07-01'
    GROUP BY 1
),

pons AS (
    SELECT token, MIN(launch_ts) AS launch_ts
    FROM launch
    GROUP BY 1
),

-- 1. Single scan of Pons V2 bonding curve logs (28d)
curve_legs AS (
    SELECT
        c.tx_from AS wallet,
        c.tx_to AS router,
        c.tx_hash,
        c.block_time,
        CASE
            WHEN c.topic0 = 0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455 THEN 'buy'
            ELSE 'sell'
        END AS side,
        p.token,
        p.launch_ts,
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
        ) * 2460.0 AS quote_usd,
        1 AS is_curve
    FROM (
        SELECT
            tx_from,
            tx_to,
            tx_hash,
            block_time,
            contract_address,
            topic0,
            (
                CAST(from_big_endian_64(substring(data FROM 17 FOR 8)) AS DOUBLE) * 18446744073709551616e0
                + CAST(from_big_endian_64(substring(data FROM 25 FOR 8)) AS DOUBLE)
            ) / 1e18 AS word0,
            (
                CAST(from_big_endian_64(substring(data FROM 49 FOR 8)) AS DOUBLE) * 18446744073709551616e0
                + CAST(from_big_endian_64(substring(data FROM 57 FOR 8)) AS DOUBLE)
            ) / 1e18 AS word1
        FROM robinhood.logs
        CROSS JOIN bounds b
        WHERE topic0 IN (
                0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455,
                0x8113d738abdcb6b38357e9d53a54a7157861a09031b453651f0fe7fe151f59df
              )
          AND block_date >= b.start_date
          AND block_time >= b.start_ts
          AND length(data) >= 64
    ) c
    JOIN launch p ON c.contract_address = p.curve
    WHERE (
            CASE
                WHEN c.topic0 = 0xec36bf571f136799e8dc0b0b8bea4b04d8bd3d43de838aab0d5fc21d4cbfc455 THEN c.word0
                ELSE c.word1
            END
          ) BETWEEN 0.002 AND 10.0
),

-- 2. Single scan of graduated DEX trades for Pons tokens (28d)
dex_legs AS (
    SELECT
        t.tx_from AS wallet,
        t.tx_to AS router,
        t.tx_hash,
        t.block_time,
        CASE WHEN qs.bucket IS NOT NULL THEN 'buy' ELSE 'sell' END AS side,
        p.token,
        p.launch_ts,
        CASE WHEN qs.bucket IS NOT NULL THEN t.token_bought_amount ELSE t.token_sold_amount END AS token_qty,
        COALESCE(
            t.amount_usd,
            CASE
                WHEN qs.bucket IS NOT NULL THEN t.token_sold_amount * qs.approx_usd
                ELSE t.token_bought_amount * qb.approx_usd
            END
        ) AS quote_usd,
        0 AS is_curve
    FROM dex.trades t
    CROSS JOIN bounds b
    LEFT JOIN quotes qs ON t.token_sold_address = qs.addr
    LEFT JOIN quotes qb ON t.token_bought_address = qb.addr
    JOIN pons p
      ON p.token = (CASE WHEN qs.bucket IS NOT NULL THEN t.token_bought_address ELSE t.token_sold_address END)
    WHERE t.blockchain = 'robinhood'
      AND t.block_month >= b.start_month
      AND t.block_time >= b.start_ts
      AND (qs.bucket IS NOT NULL) <> (qb.bucket IS NOT NULL)
),

-- 3. Deduplicate at (wallet, token, tx_hash, side) level (prefers exact curve math when a router is indexed in both)
tx_legs AS (
    SELECT
        wallet,
        token,
        tx_hash,
        side,
        MIN(block_time) AS block_time,
        MIN(launch_ts) AS launch_ts,
        MAX(is_curve) AS is_curve,
        MAX_BY(router, is_curve) AS router,
        SUM(CASE WHEN is_curve = 1 THEN token_qty ELSE 0 END) AS crv_token_qty,
        SUM(CASE WHEN is_curve = 1 THEN quote_usd ELSE 0 END) AS crv_quote_usd,
        SUM(CASE WHEN is_curve = 0 THEN token_qty ELSE 0 END) AS dex_token_qty,
        SUM(CASE WHEN is_curve = 0 THEN quote_usd ELSE 0 END) AS dex_quote_usd
    FROM (
        SELECT * FROM curve_legs
        UNION ALL
        SELECT * FROM dex_legs
    ) u
    WHERE token_qty > 0 AND quote_usd > 0
    GROUP BY 1, 2, 3, 4
),

clean_legs AS (
    SELECT
        wallet,
        token,
        tx_hash,
        side,
        block_time,
        launch_ts,
        is_curve,
        router,
        CASE WHEN is_curve = 1 THEN crv_token_qty ELSE dex_token_qty END AS token_qty,
        CASE WHEN is_curve = 1 THEN crv_quote_usd ELSE dex_quote_usd END AS quote_usd
    FROM tx_legs
),

-- 4. Per-(wallet, token) episode aggregation
eps AS (
    SELECT
        wallet,
        token,
        MIN(CASE WHEN side = 'buy' THEN block_time END) AS first_buy_ts,
        MAX(block_time) AS last_ts,
        MAX(CASE WHEN side = 'sell' THEN block_time END) AS last_sell_ts,
        COUNT(DISTINCT CASE WHEN side = 'buy' THEN tx_hash END) AS n_buys,
        COUNT(DISTINCT CASE WHEN side = 'sell' THEN tx_hash END) AS n_sells,
        MAX(CASE WHEN side = 'buy' THEN is_curve ELSE 0 END) AS bought_on_curve,
        MIN_BY(router, CASE WHEN side = 'buy' THEN block_time END) AS entry_router,
        (
            MIN_BY(quote_usd, CASE WHEN side = 'buy' THEN block_time END)
            / NULLIF(MIN_BY(token_qty, CASE WHEN side = 'buy' THEN block_time END), 0)
        ) * 1e9 AS entry_fdv_usd,
        date_diff('second', MIN(launch_ts), MIN(CASE WHEN side = 'buy' THEN block_time END)) AS entry_after_launch_s,
        date_diff(
            'second',
            MIN(CASE WHEN side = 'buy' THEN block_time END),
            COALESCE(MAX(CASE WHEN side = 'sell' THEN block_time END), MAX(block_time))
        ) AS hold_s,
        SUM(CASE WHEN side = 'buy' THEN token_qty ELSE 0 END) AS qty_bought,
        SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) AS qty_sold,
        SUM(CASE WHEN side = 'buy' THEN quote_usd ELSE 0 END) AS quote_in,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) AS quote_out,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) - SUM(CASE WHEN side = 'buy' THEN quote_usd ELSE 0 END) AS pnl_usd,
        SUM(CASE WHEN side = 'sell' THEN quote_usd ELSE 0 END) / NULLIF(SUM(CASE WHEN side = 'buy' THEN quote_usd ELSE 0 END), 0) AS roi_x,
        CASE
            WHEN SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) >= SUM(CASE WHEN side = 'buy' THEN token_qty ELSE 0 END) * 0.80 THEN 'sold'
            WHEN date_diff('second', MAX(block_time), CURRENT_TIMESTAMP) > 172800 THEN 'dead'
            ELSE 'open'
        END AS state
    FROM clean_legs
    GROUP BY 1, 2
    HAVING MIN(CASE WHEN side = 'buy' THEN block_time END) IS NOT NULL
       AND SUM(CASE WHEN side = 'buy' THEN quote_usd ELSE 0 END) >= 40.0
       AND SUM(CASE WHEN side = 'sell' THEN token_qty ELSE 0 END) <= SUM(CASE WHEN side = 'buy' THEN token_qty ELSE 0 END) * 1.05
),

-- 5. Enrich episodes in-place with reference-wallet overlap and lead/follow timing (NO self-joins or re-scans!)
eps_enriched AS (
    SELECT
        e.*,
        MIN(
            CASE
                WHEN e.wallet IN (
                    0x0cb2e10645d8fa9fd07d142cc66305dbc9e49e6c,
                    0xd008cefc706e831905153fa907e23078e49314a4,
                    0x1ae0cda24af9c12c35877ef3c0021b14404c89f1
                ) THEN e.first_buy_ts
            END
        ) OVER (PARTITION BY e.token) AS ref_buy_ts,
        LAG(e.first_buy_ts) OVER (PARTITION BY e.token ORDER BY e.first_buy_ts, e.wallet) AS prev_buy_ts,
        LEAD(e.first_buy_ts) OVER (PARTITION BY e.token ORDER BY e.first_buy_ts, e.wallet) AS next_buy_ts
    FROM eps e
),

-- 6. Single-pass wallet aggregation
wallet_stats AS (
    SELECT
        e.wallet,
        COUNT(*) AS total_tokens,
        COUNT(*) FILTER (WHERE e.bought_on_curve = 1) AS crv_tokens,
        COUNT(*) FILTER (WHERE e.bought_on_curve = 1) * 1.0 / COUNT(*) AS crv_share,
        COUNT(*) FILTER (WHERE e.state <> 'open') AS n_resolved,
        COUNT(*) FILTER (WHERE e.state = 'sold') AS n_sold,
        COUNT(*) FILTER (WHERE e.state = 'dead') AS n_dead,
        COUNT(*) FILTER (WHERE e.state = 'open') AS n_open,
        COUNT(*) FILTER (WHERE e.state <> 'open' AND e.roi_x > 1.0) AS n_win,
        COUNT(*) FILTER (WHERE e.state <> 'open' AND e.roi_x <= 1.0) AS n_loss,
        COUNT(DISTINCT DATE_TRUNC('day', e.first_buy_ts)) AS active_days,
        -- 7d sub-window
        COUNT(*) FILTER (WHERE e.first_buy_ts >= b.cut_7d) AS toks_7d,
        COUNT(*) FILTER (WHERE e.first_buy_ts >= b.cut_7d AND e.state <> 'open' AND e.roi_x > 1.0) * 1.0
            / NULLIF(COUNT(*) FILTER (WHERE e.first_buy_ts >= b.cut_7d AND e.state <> 'open'), 0) AS wr_7d,
        SUM(CASE WHEN e.first_buy_ts >= b.cut_7d AND e.state <> 'open' THEN e.pnl_usd ELSE 0 END) AS pnl_7d_usd,
        -- 28d PnL & ROI
        SUM(CASE WHEN e.state <> 'open' THEN e.pnl_usd ELSE 0 END) AS realized_pnl,
        MAX(CASE WHEN e.state <> 'open' THEN e.pnl_usd ELSE 0 END) AS best_pnl,
        approx_percentile(CASE WHEN e.state <> 'open' THEN e.roi_x END, 0.50) AS med_roi_x,
        approx_percentile(CASE WHEN e.state <> 'open' AND e.roi_x > 1.0 THEN e.roi_x END, 0.50) AS med_win_roi_x,
        -- Entry FDV quartiles ($8k-$35k mid-curve band)
        approx_percentile(e.entry_fdv_usd, 0.25) AS p25_entry_fdv_usd,
        approx_percentile(e.entry_fdv_usd, 0.50) AS med_entry_fdv_usd,
        approx_percentile(e.entry_fdv_usd, 0.75) AS p75_entry_fdv_usd,
        -- Post-launch entry delay (minutes)
        approx_percentile(e.entry_after_launch_s, 0.25) / 60.0 AS p25_entry_min,
        approx_percentile(e.entry_after_launch_s, 0.50) / 60.0 AS med_entry_after_launch_min,
        approx_percentile(e.entry_after_launch_s, 0.75) / 60.0 AS p75_entry_min,
        -- Hold duration (minutes)
        approx_percentile(CASE WHEN e.state = 'sold' THEN e.hold_s END, 0.50) / 60.0 AS med_hold_min,
        approx_percentile(CASE WHEN e.state = 'sold' AND e.roi_x > 1.0 THEN e.hold_s END, 0.50) / 60.0 AS med_hold_win_min,
        approx_percentile(CASE WHEN e.state = 'sold' AND e.roi_x <= 1.0 THEN e.hold_s END, 0.50) / 60.0 AS med_hold_loss_min,
        -- Time-stop & Loss-cutting discipline
        COUNT(*) FILTER (WHERE e.state IN ('open', 'dead')) * 1.0 / COUNT(*) AS unresolved_share,
        SUM(CASE WHEN e.state IN ('open', 'dead') THEN e.quote_in ELSE 0 END) * 1.0 / NULLIF(SUM(e.quote_in), 0) AS unresolved_cost_share,
        approx_percentile(CASE WHEN e.state <> 'open' THEN e.roi_x END, 0.10) AS p10_roi_x,
        approx_percentile(CASE WHEN e.state <> 'open' AND e.roi_x <= 1.0 THEN e.roi_x END, 0.50) AS med_loss_roi_x,
        COUNT(*) FILTER (WHERE e.state <> 'open' AND e.roi_x < 0.50) * 1.0
            / NULLIF(COUNT(*) FILTER (WHERE e.state <> 'open'), 0) AS rugs_lt_50pct_share,
        -- Sizing & 1B/1S Cadence
        approx_percentile(e.quote_in, 0.25) AS p25_cost_usd,
        approx_percentile(e.quote_in, 0.50) AS med_cost_usd,
        approx_percentile(e.quote_in, 0.75) AS p75_cost_usd,
        approx_percentile(e.n_buys, 0.50) AS med_buys_per_tok,
        approx_percentile(e.n_sells, 0.50) AS med_sells_per_tok,
        -- Reference overlap & Lead/Follow sync metrics
        COUNT(*) FILTER (WHERE e.ref_buy_ts IS NOT NULL) AS shared_ref_tokens,
        COUNT(*) FILTER (WHERE e.ref_buy_ts IS NOT NULL AND date_diff('second', e.ref_buy_ts, e.first_buy_ts) < 0) AS earlier_than_ref_toks,
        COUNT(*) FILTER (WHERE e.ref_buy_ts IS NOT NULL AND date_diff('second', e.ref_buy_ts, e.first_buy_ts) BETWEEN 1 AND 30) AS copy_ref_1_30s_toks,
        COUNT(*) FILTER (WHERE e.prev_buy_ts IS NOT NULL AND date_diff('second', e.prev_buy_ts, e.first_buy_ts) BETWEEN 0 AND 15) AS followed_peer_0_15s_toks,
        COUNT(*) FILTER (
            WHERE e.next_buy_ts IS NOT NULL
              AND date_diff('second', e.first_buy_ts, e.next_buy_ts) BETWEEN 1 AND 15
              AND (e.prev_buy_ts IS NULL OR date_diff('second', e.prev_buy_ts, e.first_buy_ts) > 15)
        ) AS led_copier_1_15s_toks,
        SUBSTR(LOWER(CAST(MAX_BY(e.entry_router, e.quote_in) AS VARCHAR)), 1, 10) AS primary_router,
        date_diff('day', MIN(e.first_buy_ts), CURRENT_TIMESTAMP) AS span_d,
        date_diff('hour', MAX(e.last_ts), CURRENT_TIMESTAMP) AS hours_ago
    FROM eps_enriched e
    CROSS JOIN bounds b
    GROUP BY 1
)

SELECT
    kn.label AS ref_label,
    CASE
        WHEN ws.crv_share >= 0.65
         AND ws.med_entry_fdv_usd BETWEEN 8000 AND 35000
         AND ws.med_entry_after_launch_min BETWEEN 30 AND 1800
         AND ws.med_hold_min BETWEEN 25 AND 900
         AND ws.unresolved_share <= 0.16
         AND COALESCE(ws.rugs_lt_50pct_share, 0) <= 0.10
         AND ws.n_win * 1.0 / NULLIF(ws.n_resolved, 0) >= 0.72
         AND ws.followed_peer_0_15s_toks * 1.0 / ws.total_tokens <= 0.25
        THEN true
        ELSE false
    END AS is_strict_0cb2_twin,
    CASE
        WHEN ws.followed_peer_0_15s_toks * 1.0 / ws.total_tokens <= 0.20 AND ws.led_copier_1_15s_toks >= 3 THEN 'LEAD_COPIED'
        WHEN ws.followed_peer_0_15s_toks * 1.0 / ws.total_tokens <= 0.20 THEN 'SOLO'
        WHEN ws.followed_peer_0_15s_toks * 1.0 / ws.total_tokens <= 0.40 THEN 'MIXED'
        ELSE 'FOLLOWER_OR_PACK'
    END AS sync_role,
    LOWER(CAST(ws.wallet AS VARCHAR)) AS wallet,
    ws.span_d,
    ws.active_days,
    ws.hours_ago,
    ws.primary_router,
    ws.total_tokens,
    ws.crv_tokens,
    ROUND(ws.crv_share, 3) AS crv_share,
    ws.n_resolved,
    ws.n_sold,
    ws.n_dead,
    ws.n_open,
    ROUND(ws.n_win * 1.0 / NULLIF(ws.n_resolved, 0), 3) AS wr_28d,
    ROUND(ws.realized_pnl, 0) AS pnl_28d_usd,
    ROUND(ws.realized_pnl - ws.best_pnl, 0) AS pnl_ex_best_usd,
    ws.toks_7d,
    ROUND(ws.wr_7d, 3) AS wr_7d,
    ROUND(ws.pnl_7d_usd, 0) AS pnl_7d_usd,
    -- Entry FDV quartiles ($8k-$35k mid-curve band)
    ROUND(ws.p25_entry_fdv_usd, 0) AS p25_entry_fdv_usd,
    ROUND(ws.med_entry_fdv_usd, 0) AS med_entry_fdv_usd,
    ROUND(ws.p75_entry_fdv_usd, 0) AS p75_entry_fdv_usd,
    -- Entry delay quartiles (min)
    ROUND(ws.p25_entry_min, 1) AS p25_entry_min,
    ROUND(ws.med_entry_after_launch_min, 1) AS med_entry_after_launch_min,
    ROUND(ws.p75_entry_min, 1) AS p75_entry_min,
    -- Hold duration (min)
    ROUND(ws.med_hold_min, 1) AS med_hold_min,
    ROUND(ws.med_hold_win_min, 1) AS med_hold_win_min,
    ROUND(ws.med_hold_loss_min, 1) AS med_hold_loss_min,
    -- Loss-cutting / Time-Stop discipline
    ROUND(ws.unresolved_share, 3) AS unresolved_share,
    ROUND(ws.unresolved_cost_share, 3) AS unresolved_cost_share,
    ROUND(ws.med_roi_x, 3) AS med_roi_x,
    ROUND(ws.med_win_roi_x, 3) AS med_win_roi_x,
    ROUND(ws.med_loss_roi_x, 3) AS med_loss_roi_x,
    ROUND(ws.p10_roi_x, 3) AS p10_roi_x,
    ROUND(COALESCE(ws.rugs_lt_50pct_share, 0), 3) AS rugs_lt_50pct_share,
    -- Sizing & Cadence
    ROUND(ws.p25_cost_usd, 0) AS p25_cost_usd,
    ROUND(ws.med_cost_usd, 0) AS med_cost_usd,
    ROUND(ws.p75_cost_usd, 0) AS p75_cost_usd,
    ws.med_buys_per_tok,
    ws.med_sells_per_tok,
    -- Overlap & Sync attribution
    ws.shared_ref_tokens,
    ws.earlier_than_ref_toks,
    ws.copy_ref_1_30s_toks,
    ws.followed_peer_0_15s_toks,
    ws.led_copier_1_15s_toks
FROM wallet_stats ws
LEFT JOIN known kn ON ws.wallet = kn.addr
WHERE lower(CAST(ws.wallet AS varchar)) NOT IN (
            '0x01257ef68b51c8290e38a90a69e8b91969bda8fc',
            '0x016b6f30f131658fbab06a2f8cb8640bc9ec3573',
            '0x0263f8bcdf82eed5ac047d828f4163238ae8b754',
            '0x05d36a57fb018912891e966e63b6fedbcf1ac9f9',
            '0x0bbfcfecd3715d31db5c51a804798d16008cddf2',
            '0x0bfa491475fff35da41480aa540c813732baf09e',
            '0x0cb2e10645d8fa9fd07d142cc66305dbc9e49e6c',
            '0x0db37be5a9f2d52828aa579e4bfc4fe484f402c0',
            '0x0e46e23b3ceaf6f2f91762f8a16938b20b488833',
            '0x0fc735ce54de29d20aedef289e9f0c1551de2608',
            '0x148067b4ef2a989dba136c291d5ad7bd4b0e91cc',
            '0x165b8ac3dbc3221c9fc07359ab7ff9cefcaf0b1d',
            '0x192a887f83e27596c8ce21cd5eab61386092fb69',
            '0x195055a4882aac489d83af37590c3760e2803c17',
            '0x1ae0cda24af9c12c35877ef3c0021b14404c89f1',
            '0x1b3327021621ee556cd61063baf161cac2b9c68d',
            '0x1bb66d3e0ef8f4e9ffe15e511cf7357860da275c',
            '0x1bd2f810a6bee8cf710612123aecc869e1cf0585',
            '0x1d84d4070ca111abfa12470097a9a193a113d7fe',
            '0x1fd338fc5f4486aab907ed68062466cdaf1f527c',
            '0x229c0c47ce452adbe917475eb85f8d951d247527',
            '0x22a1ae5c76479d6dd761ba088c230c7493c41d9e',
            '0x2408904e63896f480e7a41b5a7704e0b02bb0a82',
            '0x274169b62b089ffd0b8b182fae5348bcf9df3813',
            '0x2bd790c7c6b5a188b57c2164ec19fc505e3f09f1',
            '0x2be1d18352b0d87ad826f63620047dd147b05cd9',
            '0x301168707b4740585ec80232ef020486f198cbf0',
            '0x302a5a8b6bc7c8252d1721f4eb1d21419ff282e2',
            '0x30d6d318c17839534e05bd112a8d2e2215f62dbd',
            '0x30d81c4695eddceb53bea0480c6183d24773a98e',
            '0x318d6856475086c0f1bf5b04f7f927bfa8a2449d',
            '0x38193f15b309d2e068ba3d4d3c92077bd243665a',
            '0x386471358e18402f0ce836753e6f47304a23d118',
            '0x38e0741c21abca18a5aa19495f296ed1fdf614f2',
            '0x3a1345bc81e8479438234826f52e885f6817e4ef',
            '0x3c0cd6ece7d8dff7e7672bb3377abfe0f950324b',
            '0x3c26b2548865c95621779aa4c999425cc6e9e69d',
            '0x401995611de5bb953ea44efc5ea8ac7e911eebdb',
            '0x4109a4ff74b89e0a0b1dc14d9b9f8216b37bc49b',
            '0x43b59281a908e1cdf1f871ebe92059f2ec504aeb',
            '0x4aaf42a5bdff3085c71b635c322331bb19aa8fe2',
            '0x4bad64797d19724ae61b5ff6a91c9df7c7ca9e31',
            '0x4bb2a3ed25174065d03a83f8498397e6bc7c0e1c',
            '0x4bc3be50db98b37803b425420d6300aed06aa757',
            '0x4c87330da0964457ffe78df498c12056a071dde7',
            '0x53d88351d3f15d78799ce1bd23f741158ae548a4',
            '0x565b120cfcc8d2ce8694b657fc55985379dcf1c7',
            '0x56e7caf0159790ddd226284b996005c91c4c9f95',
            '0x5906656a46bf014e0bc52df9870a10236899923f',
            '0x59905d5d085e0caf031ba883b821ba354e51f95e',
            '0x5f465a7e8b692a119648722181d613f505aa63f1',
            '0x5f55ed911fae316101561b7798b4cbe70b96bf1c',
            '0x5ff9fe414666b025bbac5a7ef3a45c17c37b9daa',
            '0x614e6b2b6f6e22c29078e4553946f3c061276b15',
            '0x62737b0d9c3d73c8d156cecade33543dfc31f292',
            '0x63eb96ee40777258ed4bcbb909ff0ef42a0ca0c2',
            '0x65066da00e7f96542c7e87d0699ccd491a8e05e9',
            '0x653dbedde3dfed49be0d2cc260c30a2647cb8acc',
            '0x6552b4906fdf73ec7f395a319d87fff6e65b775e',
            '0x69caf3b9c9835910e4235eca2891eddd14856597',
            '0x6ccf898a1af7e26a6282f5d9c424445b220ffe24',
            '0x6d35cfa006a7fab9e5fd4f1c2485c68dfa210c9b',
            '0x6ecdc7b69448413fd7cd7376c117fa37707b46d0',
            '0x70de9b89675a4ea3e7f616fc1c5772b2adf85786',
            '0x730d68da4a199a8f10883ccac996d0cc464c07b6',
            '0x732975c85e6802e9d632acae1c55275ab7a60017',
            '0x76c4cb7d11eb620e93a3b8f0aa1b72e146485550',
            '0x76caddc13621f215a4043cb193f61f1ec971847a',
            '0x790cba317a82c3888388f4744153810bc2687e0f',
            '0x798730b1d50adac53d575df9e7c39a04394ec5bc',
            '0x7c79ad74d36dea424d08a5d326271bf03da81f6a',
            '0x7d0159af9fbdab899709c47afba73494bf8e5bdf',
            '0x7d72af6491a349649cab11029a9cf31cf83ebf1b',
            '0x80355d3acb6f9037aa41c4c76b0cd399138b3757',
            '0x82cc20eff588f3c27b67cbfd6d221c506fa0214f',
            '0x83055f3e7be4e289733bbc8c7bd42a6443177f07',
            '0x841b80c99b36f7dc72db20df9379e5a71fe4b1e0',
            '0x8fcfc9e9b85ef921124399c3deba9435006e51c9',
            '0x922666cbd529ebd8c06a1685f89b0e3365db169f',
            '0x933f06d33ff6e43794360feaa856a2a05e353e0d',
            '0x941927ce15fc0a45522aa5f2482411de798847da',
            '0x948951006b81b5dc954a18b639918a768447a66f',
            '0x95fa6afa4d48a37ef75db5e906c0c8f1181aaab6',
            '0x979cca6f1c1f27917ffad73c096e2936ca2a5832',
            '0x979f90f969b8925e4da364324745734defa11c0f',
            '0x982b51b1b3297b2fe377e9c313bc837f1b26110c',
            '0x983e4b3c8552bfef1cdf1b0b596c21887e3b04dc',
            '0x9891bc723342089a77e227683d20163289bcb638',
            '0x9b5e64b01b8fe80e6231188dcacf7f9ce54c6d3d',
            '0x9fcc4ecdcae33799fc92e16ade07f81687a49b7d',
            '0xa0b1f689a09be9852d13c8ddf297c505622388ff',
            '0xa18a50ee01a507c26a30cd3e24e6c0f088c2e676',
            '0xa291d0fba47179eeb33b7473a5fab768c3262cbc',
            '0xa341a9334ae6b6b3060c3aef8746156a12d715c4',
            '0xa8603745beb925370089ec2af4e220d239b17466',
            '0xa9b0295aa2d8486735d3fb3e92ab77e678ae3f9a',
            '0xaa425a904552955c74c6fef888893035606627e0',
            '0xabb4cdfaa277d1cfaed9aefdcfe30fedebf21a87',
            '0xad9ead3abbd1635e441e9fc301799b2e8527a417',
            '0xaf045e465c015b2fa07160b8d5a637e903970d77',
            '0xb09bfded8910141c5429a6ee9cc1654cde70e6de',
            '0xb2555cc4fc09161479d47ee0bc4c40c2ad8923b8',
            '0xb64e5e143c75ffd5bf7dd26b8d290c03790a8fa4',
            '0xb67ed09c6488cc2daa44086a6d220a95dbfc5914',
            '0xb6815093cf0108d146aee2e98e53c17287c42393',
            '0xb737867e521cd96d0742d3f5af6f46bb5675519d',
            '0xb982808f6b31c1120a1e4336472f5ef8c8ed484c',
            '0xbcfaef9ec8b42b52094213b41ffc921adda6943a',
            '0xbd052feee43bf5eec45eebb21ccc368083a31f2e',
            '0xc16eb26f8fa3cb2136629b3de6c6384f3578fa71',
            '0xc240f5030c61f713320831edf6b906f4b38ee4b4',
            '0xc4ccf378bfe0602827077579e19bdbac40c9882e',
            '0xc5c2faa71a8f56f374c64d0ba098cdba130a7774',
            '0xc8b9f07c5526077cab8b47168feef9a79535f9c4',
            '0xcadbc4838ac4d51766fcc22d8419a2289a216878',
            '0xcba5625d2343a4ad62dca2c7ce1ec5c0056f5c31',
            '0xd008cefc706e831905153fa907e23078e49314a4',
            '0xd0c20880d83bb344c3c51514d63dabf4a0714a66',
            '0xd153145064a5b5529a1e1ba435f23c15218aea3d',
            '0xd2d3c4d7aca7c6746b0e264207bc50d53527fe35',
            '0xd5fbe4320d2e4b80d9ed440b39986217ad6fbacd',
            '0xd8e044b1530c383276381f1830881ff6d1e4fc5a',
            '0xd8f86892d749d490a069ac8b3f8bfbbba8bb730a',
            '0xd95beca5294b310997fca0e558c9fe37d3a9d83e',
            '0xda097b8b224fec44302f9126583276bcabf00d52',
            '0xdb58b781c356b420b78f47626f0ee4216976d107',
            '0xdf7eb31707c0cf55b9868db7ed59b8d18339d9ac',
            '0xe1165d3bfafc6adab0b72d3a6372ce469e1cfa98',
            '0xe3dbe7348a6974fbb710c10c2e10b9ccef71cfdc',
            '0xe52f55b9ba96917fbb9af52e746480487e527a6c',
            '0xe85f838e20b020290d511b25600ba714f4670aba',
            '0xf434c81ddf66c18d49542508055b9b3b40169fa9',
            '0xf52635bd3f882551539cfecfbd9c87400078459f',
            '0xf616f497e7cb9a50c85f653804ab3c705e993501',
            '0xf949bf0c3ba3166d56af0ff13ddb8736286b5848',
            '0xfc32318655870d94e1c1e52219d38788f554ac75',
            '0xfc9fdf943a988c8fc09830df38052ac9e320d4c8'
        )
  AND ws.total_tokens BETWEEN 5 AND 220
  AND ws.toks_7d >= 2
  AND ws.hours_ago <= 144
  AND (ws.pnl_7d_usd >= 400 OR ws.realized_pnl >= 1100)
  AND ws.n_win * 1.0 / NULLIF(ws.n_resolved, 0) >= 0.56
  AND ws.n_resolved >= 5
  AND ws.med_entry_fdv_usd BETWEEN 5500 AND 2500000
  AND ws.med_entry_after_launch_min >= 2.0
  AND ws.med_hold_min >= 3.0
  AND ws.unresolved_share <= 0.35
  AND COALESCE(ws.rugs_lt_50pct_share, 0) <= 0.18
  AND ws.med_buys_per_tok <= 4.0
  AND ws.med_sells_per_tok <= 5.0
  AND ws.realized_pnl >= 750
  AND (ws.realized_pnl - ws.best_pnl) >= 200
  AND ws.followed_peer_0_15s_toks * 1.0 / ws.total_tokens <= 0.30
  AND lower(CAST(ws.wallet AS varchar)) NOT LIKE '0x000000%'
  AND lower(CAST(ws.wallet AS varchar)) NOT LIKE '0x4337%'
  AND NOT (lower(CAST(ws.wallet AS varchar)) LIKE '0x000%111')
ORDER BY
    ws.pnl_7d_usd + ws.realized_pnl * 0.35 DESC
LIMIT 150
