-- 2cb2 / 917f vault book — full style.
--
-- These are execution vaults. The signer is a hot EOA. Tokens live on
-- the contract. dex.trades keyed on tx_from will show the hot wallet or
-- nothing. This query uses erc20_robinhood.evt_Transfer to/from the vault
-- (same object Basedbot sees).
--
-- Vaults:
--   0x2cb2a174e10c2e14b797f4d276053ac0693ca1b1  2cb2  (from 7 Sep, selector 0x2bb016c2)
--   0x917f1a999a6657c6d60365b2cfa8059dfb034aca  917f  (from 18 Sep, 73-byte packed)
--
-- Stocks are quotes, not memes. USDG/WETH too. Meme in = buy, meme out = sell.
--
-- Three result parts (UNION ALL, sort by part):
--   A_style  one row per vault
--   B_holds  hold-band × first vs add
--   C_quotes which quote paid the meme
--
-- If it times out: set both INTERVAL '14' DAY to '7'.
-- Pass: 2cb2 A_style n_txs > 0. Fail: n_txs = 0 (wrong table / too-tight window).

WITH
bounds AS (
    SELECT CURRENT_TIMESTAMP - INTERVAL '14' DAY AS start_ts
),

vaults AS (
    SELECT addr, label
    FROM (
        VALUES
            (0x2cb2a174e10c2e14b797f4d276053ac0693ca1b1, '2cb2'),
            (0x917f1a999a6657c6d60365b2cfa8059dfb034aca, '917f')
    ) AS t(addr, label)
),

-- Funding / working quote. Anything else touching the vault is a meme.
quotes AS (
    SELECT addr, bucket
    FROM (
        VALUES
            (0x5fc5360d0400a0fd4f2af552add042d716f1d168, 'USDG'),
            (0x0bd7d308f8e1639fab988df18a8011f41eacad73, 'WETH'),
            (0xd0601ce157db5bdc3162bbac2a2c8af5320d9eec, 'NVDA'),
            (0x4a0e65a3eccec6dbe60ae065f2e7bb85fae35eea, 'SPCX'),
            (0xaf3d76f1834a1d425780943c99ea8a608f8a93f9, 'AAPL'),
            (0x2e0847e8910a9732eb3fb1bb4b70a580adad4fe3, 'GOOGL'),
            (0x117cc2133c37b721f49de2a7a74833232b3b4c0c, 'SPY'),
            (0xc9a981fee1f9dec688bb123ccdecc63d0debfc4e, 'GLD'),
            (0x1b0e319c6a659f002271b69db8a7df2f911c153e, 'GME'),
            (0x92fd66527192e3e61d4ddd13322aa222de86f9b5, 'SGOV'),
            (0x4ea005168d7f09a7a0ba9d1def21a479950e44c2, 'COST'),
            (0x1d11f0496982706c5e14a514d4e79f2e6bde4516, 'DJT'),
            (0x411efb0e7f985935daec3d4c3ebaea0d0ad7d89f, 'SLV'),
            (0xd5f3879160bc7c32ebb4dc785f8a4f505888de68, 'QQQ'),
            (0xe93237c50d904957cf27e7b1133b510c669c2e74, 'MSFT'),
            (0x05a3d1cd21d0c88145e82600e62e7e496e0f222b, 'AMC'),
            (0xc0d6457c16cc70d6790dd43521c899c87ce02f35, 'META'),
            (0xa30fa36db767ad9ed3f7a60fc79526fb4d56d344, 'USO'),
            (0x12f190a9f9d7d37a250758b26824b97ce941bf54, 'AMZN'),
            (0x322f0929c4625ed5bad873c95208d54e1c003b2d, 'TSLA'),
            (0x4e62068525ab11fe768e29dfd00ef909b9803016, 'LULU'),
            (0x980dcf6766fa79f5cf0c4aadb3ab477ff15a9619, 'IBM'),
            (0xccee82fe024c36fa15e1005ede3e9e4787e23d09, 'HIMS'),
            (0xe0444ef8bf4ed74f74fd73686e2ddf4c1c5591e8, 'NFLX'),
            (0x116f00968269b7bfbad4109ce591d6e74c0601d4, 'NET'),
            (0xec262a75e413fafd0df80480274532c79d42da09, 'MSTR'),
            (0x05b37fb53a299a1b874a619e1c4c404d52c36f4c, 'RDDT'),
            (0xf53f66751b1eff985311b693531e3290f600c410, 'SHOP'),
            (0xad25ac6c84d497db898fa1e8387bf6af3532a1c4, 'BABA'),
            (0xdf0992e440dd0be65bd8439b609d6d4366bf1cb5, 'CRCL'),
            (0x5e81213613b6b86eab4c6c50d718d34359459786, 'TTWO'),
            (0xb1bf26c1d20ff267a4f93550d1e0d06ac40a114b, 'RIVN'),
            (0xf0c4bf4c582cb3836e98394b1d4e7b7281101be8, 'RBLX'),
            (0x822cc93ffd030293e9842c30bbd678f530701867, 'BE'),
            (0x86923f96303d656e4aa86d9d42d1e57ad2023fdc, 'AMD'),
            (0xff080c8ce2e5feadaca0da81314ae59d232d4afd, 'MU'),
            (0xc72b96e0e48ecd4dc75e1e45396e26300bc39681, 'INTC'),
            (0x6330d8c3178a418788df01a47479c0ce7ccf450b, 'COIN'),
            (0xb90a19ff0af67f7779aff50a882a9cff42446400, 'SNDK'),
            (0x894e1ec2d74ffe5aef8dc8a9e84686accb964f2a, 'PLTR'),
            (0x941ae714ec6d8130c7b75d67160ca08f1e7d11dd, 'DELL')
    ) AS t(addr, bucket)
),

xfers AS (
    SELECT
        v.label,
        v.addr AS vault,
        t.evt_tx_hash AS tx,
        t.evt_index,
        t.evt_block_time AS ts,
        t.evt_block_number AS blk,
        t.contract_address AS token,
        t."from" AS sender,
        t."to" AS receiver,
        t.value,
        q.bucket AS quote_bucket,
        CASE WHEN t."to" = v.addr THEN 'in' ELSE 'out' END AS dir
    FROM erc20_robinhood.evt_Transfer t
    CROSS JOIN bounds b
    JOIN vaults v
      ON t."to" = v.addr OR t."from" = v.addr
    LEFT JOIN quotes q ON t.contract_address = q.addr
    WHERE t.evt_block_time >= b.start_ts
),

-- One row per (vault, tx): what moved.
tx AS (
    SELECT
        label,
        vault,
        tx,
        MIN(ts) AS ts,
        MIN(blk) AS blk,
        MAX(CASE WHEN quote_bucket IS NULL AND dir = 'in'  THEN 1 ELSE 0 END) AS meme_in,
        MAX(CASE WHEN quote_bucket IS NULL AND dir = 'out' THEN 1 ELSE 0 END) AS meme_out,
        MAX(CASE WHEN quote_bucket = 'USDG' THEN 1 ELSE 0 END) AS has_usdg,
        MAX(CASE WHEN quote_bucket = 'WETH' THEN 1 ELSE 0 END) AS has_weth,
        MAX(CASE WHEN quote_bucket IS NOT NULL
                  AND quote_bucket NOT IN ('USDG', 'WETH') THEN 1 ELSE 0 END) AS has_stock,
        MAX(quote_bucket) AS any_quote
    FROM xfers
    GROUP BY 1, 2, 3
),

tx_kind AS (
    SELECT
        *,
        CASE
            WHEN meme_in = 1 AND meme_out = 0 THEN 'buy'
            WHEN meme_in = 0 AND meme_out = 1 THEN 'sell'
            WHEN meme_in = 1 AND meme_out = 1 THEN 'rotate'
            ELSE 'quote_only'
        END AS side,
        CASE
            WHEN has_stock = 1 THEN 'stock'
            WHEN has_usdg  = 1 THEN 'USDG'
            WHEN has_weth  = 1 THEN 'WETH'
            WHEN meme_in + meme_out >= 1 THEN 'meme_only'
            ELSE 'other'
        END AS quote_leg
    FROM tx
),

-- Meme legs only, for sessions.
meme AS (
    SELECT
        x.label,
        x.vault,
        x.tx,
        x.evt_index,
        x.ts,
        x.token,
        x.dir
    FROM xfers x
    WHERE x.quote_bucket IS NULL
),

-- USD on the same tx: USDG face + dex.trades amount_usd if Dune priced it.
usdg_tx AS (
    SELECT
        label,
        vault,
        tx,
        SUM(CASE
                WHEN quote_bucket = 'USDG' AND dir = 'out' THEN value / 1e6
                WHEN quote_bucket = 'USDG' AND dir = 'in'  THEN -value / 1e6
                ELSE 0
            END) AS usdg_paid
    FROM xfers
    WHERE quote_bucket = 'USDG'
    GROUP BY 1, 2, 3
),

dex_usd AS (
    SELECT
        t.tx_hash AS tx,
        SUM(t.amount_usd) AS amount_usd
    FROM dex.trades t
    CROSS JOIN bounds b
    JOIN vaults v ON t.tx_to = v.addr
    WHERE t.blockchain = 'robinhood'
      AND t.block_time >= b.start_ts
      AND t.amount_usd > 0
    GROUP BY 1
),

meme_priced AS (
    SELECT
        m.*,
        CASE WHEN m.dir = 'in' THEN 'buy' ELSE 'sell' END AS side,
        COALESCE(d.amount_usd, ABS(u.usdg_paid)) AS usd
    FROM meme m
    LEFT JOIN usdg_tx u
      ON m.label = u.label AND m.vault = u.vault AND m.tx = u.tx
    LEFT JOIN dex_usd d ON m.tx = d.tx
),

lagged AS (
    SELECT
        label, vault, token, side, ts, tx, evt_index, usd,
        LAG(side) OVER (
            PARTITION BY vault, token
            ORDER BY ts, tx, evt_index
        ) AS prev_side
    FROM meme_priced
),

numbered AS (
    SELECT
        *,
        SUM(
            CASE WHEN side = 'buy' AND COALESCE(prev_side, 'sell') = 'sell'
                 THEN 1 ELSE 0 END
        ) OVER (
            PARTITION BY vault, token
            ORDER BY ts, tx, evt_index
            ROWS UNBOUNDED PRECEDING
        ) AS session_id
    FROM lagged
),

buys AS (
    SELECT
        label, vault, token, session_id, ts, usd,
        ROW_NUMBER() OVER (
            PARTITION BY vault, token, session_id
            ORDER BY ts, tx, evt_index
        ) AS buy_rn
    FROM numbered
    WHERE side = 'buy'
      AND session_id > 0
),

sells AS (
    SELECT
        label, vault, token, session_id, ts, usd,
        ROW_NUMBER() OVER (
            PARTITION BY vault, token, session_id
            ORDER BY ts, tx, evt_index
        ) AS sell_rn,
        COUNT(*) OVER (
            PARTITION BY vault, token, session_id
        ) AS n_sells
    FROM numbered
    WHERE side = 'sell'
      AND session_id > 0
),

sessions AS (
    SELECT
        b.label,
        b.vault,
        b.token,
        b.session_id,
        MIN(b.ts) AS t0,
        MIN(s.ts) AS t_first_sell,
        MAX(s.ts) AS t_close,
        COUNT(DISTINCT b.buy_rn) AS n_buys,
        MAX(s.n_sells) AS n_sells,
        SUM(b.usd) AS buy_usd,
        SUM(s.usd) AS sell_usd,
        DATE_DIFF('second', MIN(b.ts), MIN(s.ts)) AS dt_first_sell,
        DATE_DIFF('second', MIN(b.ts), MAX(s.ts)) AS dt_close
    FROM buys b
    JOIN sells s
      ON b.vault = s.vault
     AND b.token = s.token
     AND b.session_id = s.session_id
     AND s.sell_rn = 1
    GROUP BY 1, 2, 3, 4
),

gaps AS (
    SELECT
        vault,
        DATE_DIFF('second', LAG(ts) OVER (PARTITION BY vault ORDER BY ts, tx), ts) AS gap_s
    FROM tx_kind
),

gap_stats AS (
    SELECT
        vault,
        approx_percentile(gap_s, 0.5) AS med_gap_s
    FROM gaps
    WHERE gap_s IS NOT NULL
    GROUP BY 1
),

sess_stats AS (
    SELECT
        vault,
        COUNT(*) AS n_sessions,
        SUM(CASE WHEN n_buys > 1 THEN 1 ELSE 0 END) AS n_sessions_with_adds,
        SUM(CASE WHEN n_buys > 1 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_sessions_with_adds,
        approx_percentile(dt_first_sell, 0.5) AS med_first_sell_s,
        approx_percentile(dt_close, 0.5) AS med_session_s,
        SUM(CASE WHEN dt_first_sell <= 60  THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_first_sell_le_60s,
        SUM(CASE WHEN dt_first_sell <= 300 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_first_sell_le_5m,
        SUM(CASE WHEN dt_first_sell <= 900 THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_first_sell_le_15m,
        SUM(CASE WHEN n_buys = 1 THEN COALESCE(sell_usd, 0) - COALESCE(buy_usd, 0) ELSE 0 END) AS pnl_first_print_sessions,
        SUM(CASE WHEN n_buys > 1 THEN COALESCE(sell_usd, 0) - COALESCE(buy_usd, 0) ELSE 0 END) AS pnl_add_sessions,
        SUM(COALESCE(sell_usd, 0) - COALESCE(buy_usd, 0)) AS pnl_all_sessions
    FROM sessions
    GROUP BY 1
),

tx_stats AS (
    SELECT
        label,
        vault,
        COUNT(*) AS n_txs,
        SUM(CASE WHEN side = 'buy'    THEN 1 ELSE 0 END) AS n_buys,
        SUM(CASE WHEN side = 'sell'   THEN 1 ELSE 0 END) AS n_sells,
        SUM(CASE WHEN side = 'rotate' THEN 1 ELSE 0 END) AS n_rotate,
        COUNT(DISTINCT DATE_TRUNC('day', ts)) AS n_days,
        DATE_DIFF('hour', MIN(ts), MAX(ts)) AS window_h,
        SUM(CASE WHEN quote_leg = 'stock'     THEN 1 ELSE 0 END) AS n_stock_quoted,
        SUM(CASE WHEN quote_leg = 'USDG'      THEN 1 ELSE 0 END) AS n_usdg_quoted,
        SUM(CASE WHEN quote_leg = 'meme_only' THEN 1 ELSE 0 END) AS n_meme_only,
        SUM(CASE WHEN quote_leg = 'stock'     THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_stock_quoted,
        SUM(CASE WHEN quote_leg = 'USDG'      THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_usdg_quoted,
        SUM(CASE WHEN quote_leg = 'meme_only' THEN 1 ELSE 0 END) * 1.0 / COUNT(*) AS pct_meme_only,
        MIN(ts) AS first_ts,
        MAX(ts) AS last_ts
    FROM tx_kind
    GROUP BY 1, 2
),

part_a AS (
    SELECT
        'A_style' AS part,
        t.label,
        CAST(t.vault AS VARCHAR) AS wallet,
        CAST(NULL AS VARCHAR) AS band,
        CAST(NULL AS VARCHAR) AS quote_leg,
        t.n_txs,
        t.n_buys,
        t.n_sells,
        t.n_rotate,
        t.n_days,
        t.window_h,
        t.n_stock_quoted,
        t.n_usdg_quoted,
        t.n_meme_only,
        ROUND(t.pct_stock_quoted, 4) AS pct_stock_quoted,
        ROUND(t.pct_usdg_quoted, 4) AS pct_usdg_quoted,
        ROUND(t.pct_meme_only, 4) AS pct_meme_only,
        ROUND(g.med_gap_s, 0) AS med_gap_s,
        ROUND(s.med_first_sell_s, 0) AS med_first_sell_s,
        ROUND(s.med_session_s, 0) AS med_session_s,
        s.n_sessions,
        s.n_sessions_with_adds,
        ROUND(s.pct_sessions_with_adds, 4) AS pct_sessions_with_adds,
        ROUND(s.pct_first_sell_le_60s, 4) AS pct_first_sell_le_60s,
        ROUND(s.pct_first_sell_le_5m, 4) AS pct_first_sell_le_5m,
        ROUND(s.pct_first_sell_le_15m, 4) AS pct_first_sell_le_15m,
        ROUND(s.pnl_first_print_sessions, 0) AS pnl_first_print_sessions,
        ROUND(s.pnl_add_sessions, 0) AS pnl_add_sessions,
        ROUND(s.pnl_all_sessions, 0) AS pnl_all_sessions,
        CAST(NULL AS BIGINT) AS n,
        CAST(NULL AS DOUBLE) AS wr,
        CAST(NULL AS DOUBLE) AS pnl,
        t.first_ts,
        t.last_ts
    FROM tx_stats t
    LEFT JOIN gap_stats g ON t.vault = g.vault
    LEFT JOIN sess_stats s ON t.vault = s.vault
),

part_b AS (
    SELECT
        'B_holds' AS part,
        s.label,
        CAST(s.vault AS VARCHAR) AS wallet,
        CASE
            WHEN s.dt_first_sell < 12   THEN '0-12s'
            WHEN s.dt_first_sell < 60   THEN '12s-1m'
            WHEN s.dt_first_sell < 300  THEN '1-5m'
            WHEN s.dt_first_sell < 900  THEN '5-15m'
            WHEN s.dt_first_sell < 3600 THEN '15-60m'
            ELSE '>1h'
        END AS band,
        CASE WHEN s.n_buys > 1 THEN 'add' ELSE 'first' END AS quote_leg,
        CAST(NULL AS BIGINT) AS n_txs,
        CAST(NULL AS BIGINT) AS n_buys,
        CAST(NULL AS BIGINT) AS n_sells,
        CAST(NULL AS BIGINT) AS n_rotate,
        CAST(NULL AS BIGINT) AS n_days,
        CAST(NULL AS BIGINT) AS window_h,
        CAST(NULL AS BIGINT) AS n_stock_quoted,
        CAST(NULL AS BIGINT) AS n_usdg_quoted,
        CAST(NULL AS BIGINT) AS n_meme_only,
        CAST(NULL AS DOUBLE) AS pct_stock_quoted,
        CAST(NULL AS DOUBLE) AS pct_usdg_quoted,
        CAST(NULL AS DOUBLE) AS pct_meme_only,
        CAST(NULL AS DOUBLE) AS med_gap_s,
        CAST(NULL AS DOUBLE) AS med_first_sell_s,
        CAST(NULL AS DOUBLE) AS med_session_s,
        CAST(NULL AS BIGINT) AS n_sessions,
        CAST(NULL AS BIGINT) AS n_sessions_with_adds,
        CAST(NULL AS DOUBLE) AS pct_sessions_with_adds,
        CAST(NULL AS DOUBLE) AS pct_first_sell_le_60s,
        CAST(NULL AS DOUBLE) AS pct_first_sell_le_5m,
        CAST(NULL AS DOUBLE) AS pct_first_sell_le_15m,
        CAST(NULL AS DOUBLE) AS pnl_first_print_sessions,
        CAST(NULL AS DOUBLE) AS pnl_add_sessions,
        CAST(NULL AS DOUBLE) AS pnl_all_sessions,
        COUNT(*) AS n,
        ROUND(
            SUM(CASE WHEN s.buy_usd IS NOT NULL AND s.sell_usd IS NOT NULL
                      AND s.sell_usd > s.buy_usd THEN 1.0 ELSE 0.0 END)
            / NULLIF(SUM(CASE WHEN s.buy_usd IS NOT NULL AND s.sell_usd IS NOT NULL
                              THEN 1.0 ELSE 0.0 END), 0),
            4
        ) AS wr,
        ROUND(SUM(COALESCE(s.sell_usd, 0) - COALESCE(s.buy_usd, 0)), 0) AS pnl,
        CAST(NULL AS TIMESTAMP) AS first_ts,
        CAST(NULL AS TIMESTAMP) AS last_ts
    FROM sessions s
    GROUP BY 1, 2, 3, 4, 5
),

part_c AS (
    SELECT
        'C_quotes' AS part,
        k.label,
        CAST(k.vault AS VARCHAR) AS wallet,
        CAST(NULL AS VARCHAR) AS band,
        k.quote_leg,
        COUNT(*) AS n_txs,
        SUM(CASE WHEN k.side = 'buy'  THEN 1 ELSE 0 END) AS n_buys,
        SUM(CASE WHEN k.side = 'sell' THEN 1 ELSE 0 END) AS n_sells,
        SUM(CASE WHEN k.side = 'rotate' THEN 1 ELSE 0 END) AS n_rotate,
        CAST(NULL AS BIGINT) AS n_days,
        CAST(NULL AS BIGINT) AS window_h,
        CAST(NULL AS BIGINT) AS n_stock_quoted,
        CAST(NULL AS BIGINT) AS n_usdg_quoted,
        CAST(NULL AS BIGINT) AS n_meme_only,
        CAST(NULL AS DOUBLE) AS pct_stock_quoted,
        CAST(NULL AS DOUBLE) AS pct_usdg_quoted,
        CAST(NULL AS DOUBLE) AS pct_meme_only,
        CAST(NULL AS DOUBLE) AS med_gap_s,
        CAST(NULL AS DOUBLE) AS med_first_sell_s,
        CAST(NULL AS DOUBLE) AS med_session_s,
        CAST(NULL AS BIGINT) AS n_sessions,
        CAST(NULL AS BIGINT) AS n_sessions_with_adds,
        CAST(NULL AS DOUBLE) AS pct_sessions_with_adds,
        CAST(NULL AS DOUBLE) AS pct_first_sell_le_60s,
        CAST(NULL AS DOUBLE) AS pct_first_sell_le_5m,
        CAST(NULL AS DOUBLE) AS pct_first_sell_le_15m,
        CAST(NULL AS DOUBLE) AS pnl_first_print_sessions,
        CAST(NULL AS DOUBLE) AS pnl_add_sessions,
        CAST(NULL AS DOUBLE) AS pnl_all_sessions,
        CAST(NULL AS BIGINT) AS n,
        CAST(NULL AS DOUBLE) AS wr,
        CAST(NULL AS DOUBLE) AS pnl,
        CAST(NULL AS TIMESTAMP) AS first_ts,
        CAST(NULL AS TIMESTAMP) AS last_ts
    FROM tx_kind k
    GROUP BY 1, 2, 3, 5
)

SELECT * FROM part_a
UNION ALL
SELECT * FROM part_b
UNION ALL
SELECT * FROM part_c
ORDER BY part, label, band, quote_leg
