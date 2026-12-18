-- Vault clock-exit marks — 10 s price buckets after every vault buy.
--
-- Why: mirror_or_timer dumps at min(their first sell, hold). When the clock
-- fires first, the FIFO tapes have no price at T+hold; the live-semantics
-- replay had to interpolate between the vault's own legs, and on 2cb2 the
-- sign of the row flips with the proxy (+$6.7k / +$2.9k / −$4.1k). This
-- query pulls the market tape (dex.trades, every taker) for each meme the
-- vault bought, for a window after each buy, bucketed to 10 s.
--
-- One row per (label, token, 10 s bucket). Buckets from overlapping windows
-- are emitted once. Only buckets with at least one trade appear.
--
--   px_raw_close       USD per RAW token unit, last trade in the bucket (any side).
--                      Same units as dex_usd / meme_raw in the legs CSVs.
--   px_raw_vwap        sum(amount_usd) / sum(raw) over the bucket.
--   px_close           USD per whole token (decimal-adjusted), last trade.
--   px_raw_sell_close  last trade where the meme was SOLD (what a seller realised,
--                      net of hook fee / tax). Mark OUR clock dumps on this.
--   px_raw_buy_close   last trade where the meme was BOUGHT (what a buyer paid).
--   n_buys / n_sells   trades per side in the bucket.
--
-- A buy prints at pool × (1 + fee), a sell at pool × (1 − fee). On Pons hook
-- pools that spread is several percent, so a clock exit marked on a follower's
-- buy overstates our dump by the round trip. Use px_raw_sell_close.
--
-- Windows: 2cb2 180 s (clocks under test are 12–120 s), 917f 960 s (900 s
-- clock + one bucket). Change window_secs in vaults to widen.
--
-- Pass: rows for both labels; 2cb2 bucket_ts spans 7–20 Sep. Fail: 0 rows
-- (dex.trades has no robinhood coverage in the window) or a preview cap —
-- use Download. Too many rows: set the 917f window to 600, or change both
-- `10` in bucketed to `30`.
-- Timeout: INTERVAL '14' DAY → '7'.
--
-- Download as vault-marks.csv and drop it in Downloads.

WITH
bounds AS (
    SELECT CURRENT_TIMESTAMP - INTERVAL '14' DAY AS start_ts
),

vaults AS (
    SELECT addr, label, window_secs
    FROM (
        VALUES
            (0x2cb2a174e10c2e14b797f4d276053ac0693ca1b1, '2cb2', 180),
            (0x917f1a999a6657c6d60365b2cfa8059dfb034aca, '917f', 960)
    ) AS t(addr, label, window_secs)
),

quotes AS (
    SELECT addr
    FROM (
        VALUES
            (0x5fc5360d0400a0fd4f2af552add042d716f1d168),
            (0x0bd7d308f8e1639fab988df18a8011f41eacad73),
            (0xd0601ce157db5bdc3162bbac2a2c8af5320d9eec),
            (0x4a0e65a3eccec6dbe60ae065f2e7bb85fae35eea),
            (0xaf3d76f1834a1d425780943c99ea8a608f8a93f9),
            (0x2e0847e8910a9732eb3fb1bb4b70a580adad4fe3),
            (0x117cc2133c37b721f49de2a7a74833232b3b4c0c),
            (0xc9a981fee1f9dec688bb123ccdecc63d0debfc4e),
            (0x1b0e319c6a659f002271b69db8a7df2f911c153e),
            (0x92fd66527192e3e61d4ddd13322aa222de86f9b5),
            (0x4ea005168d7f09a7a0ba9d1def21a479950e44c2),
            (0x1d11f0496982706c5e14a514d4e79f2e6bde4516),
            (0x411efb0e7f985935daec3d4c3ebaea0d0ad7d89f),
            (0xd5f3879160bc7c32ebb4dc785f8a4f505888de68),
            (0xe93237c50d904957cf27e7b1133b510c669c2e74),
            (0x05a3d1cd21d0c88145e82600e62e7e496e0f222b),
            (0xc0d6457c16cc70d6790dd43521c899c87ce02f35),
            (0xa30fa36db767ad9ed3f7a60fc79526fb4d56d344),
            (0x12f190a9f9d7d37a250758b26824b97ce941bf54),
            (0x322f0929c4625ed5bad873c95208d54e1c003b2d),
            (0x4e62068525ab11fe768e29dfd00ef909b9803016),
            (0x980dcf6766fa79f5cf0c4aadb3ab477ff15a9619),
            (0xccee82fe024c36fa15e1005ede3e9e4787e23d09),
            (0xe0444ef8bf4ed74f74fd73686e2ddf4c1c5591e8),
            (0x116f00968269b7bfbad4109ce591d6e74c0601d4),
            (0xec262a75e413fafd0df80480274532c79d42da09),
            (0x05b37fb53a299a1b874a619e1c4c404d52c36f4c),
            (0xf53f66751b1eff985311b693531e3290f600c410),
            (0xad25ac6c84d497db898fa1e8387bf6af3532a1c4),
            (0xdf0992e440dd0be65bd8439b609d6d4366bf1cb5),
            (0x5e81213613b6b86eab4c6c50d718d34359459786),
            (0xb1bf26c1d20ff267a4f93550d1e0d06ac40a114b),
            (0xf0c4bf4c582cb3836e98394b1d4e7b7281101be8),
            (0x822cc93ffd030293e9842c30bbd678f530701867),
            (0x86923f96303d656e4aa86d9d42d1e57ad2023fdc),
            (0xff080c8ce2e5feadaca0da81314ae59d232d4afd),
            (0xc72b96e0e48ecd4dc75e1e45396e26300bc39681),
            (0x6330d8c3178a418788df01a47479c0ce7ccf450b),
            (0xb90a19ff0af67f7779aff50a882a9cff42446400),
            (0x894e1ec2d74ffe5aef8dc8a9e84686accb964f2a),
            (0x941ae714ec6d8130c7b75d67160ca08f1e7d11dd)
    ) AS t(addr)
),

-- Meme in = a vault buy. One window per (vault, token, block time).
vault_buys AS (
    SELECT DISTINCT
        v.label,
        v.window_secs,
        t.contract_address AS token,
        t.evt_block_time AS ts
    FROM erc20_robinhood.evt_Transfer t
    CROSS JOIN bounds b
    JOIN vaults v ON t."to" = v.addr
    LEFT JOIN quotes q ON t.contract_address = q.addr
    WHERE t.evt_block_time >= b.start_ts
      AND q.addr IS NULL
),

tokens AS (
    SELECT DISTINCT token FROM vault_buys
),

-- Every priced market trade on those memes, both sides, any taker.
-- side = what happened to the MEME: 'buy' = someone bought it, 'sell' = sold it.
trades AS (
    SELECT
        d.block_time,
        d.tx_hash,
        d.evt_index,
        d.token_bought_address AS token,
        'buy' AS side,
        d.amount_usd,
        d.token_bought_amount_raw AS raw_amt,
        d.token_bought_amount AS amt
    FROM dex.trades d
    CROSS JOIN bounds b
    JOIN tokens k ON d.token_bought_address = k.token
    WHERE d.blockchain = 'robinhood'
      AND d.block_time >= b.start_ts
      AND d.amount_usd > 0
      AND d.token_bought_amount_raw > 0

    UNION ALL

    SELECT
        d.block_time,
        d.tx_hash,
        d.evt_index,
        d.token_sold_address AS token,
        'sell' AS side,
        d.amount_usd,
        d.token_sold_amount_raw AS raw_amt,
        d.token_sold_amount AS amt
    FROM dex.trades d
    CROSS JOIN bounds b
    JOIN tokens k ON d.token_sold_address = k.token
    WHERE d.blockchain = 'robinhood'
      AND d.block_time >= b.start_ts
      AND d.amount_usd > 0
      AND d.token_sold_amount_raw > 0
),

-- Keep trades inside [buy, buy + window). DISTINCT collapses overlaps.
windowed AS (
    SELECT DISTINCT
        vb.label,
        tr.token,
        tr.block_time,
        tr.tx_hash,
        tr.evt_index,
        tr.side,
        tr.amount_usd,
        tr.raw_amt,
        tr.amt
    FROM trades tr
    JOIN vault_buys vb
      ON tr.token = vb.token
     AND tr.block_time >= vb.ts
     AND tr.block_time < date_add('second', vb.window_secs, vb.ts)
),

bucketed AS (
    SELECT
        label,
        token,
        from_unixtime(floor(to_unixtime(block_time) / 10) * 10) AS bucket_ts,
        COUNT(*) AS n_trades,
        SUM(amount_usd) AS vol_usd,
        SUM(amount_usd) / SUM(CAST(raw_amt AS DOUBLE)) AS px_raw_vwap,
        MAX_BY(amount_usd / CAST(raw_amt AS DOUBLE),
               to_unixtime(block_time) * 100000 + evt_index) AS px_raw_close,
        MAX_BY(amount_usd / amt,
               to_unixtime(block_time) * 100000 + evt_index) AS px_close,
        MAX_BY(amount_usd / CAST(raw_amt AS DOUBLE),
               to_unixtime(block_time) * 100000 + evt_index)
            FILTER (WHERE side = 'sell') AS px_raw_sell_close,
        MAX_BY(amount_usd / CAST(raw_amt AS DOUBLE),
               to_unixtime(block_time) * 100000 + evt_index)
            FILTER (WHERE side = 'buy') AS px_raw_buy_close,
        COUNT(*) FILTER (WHERE side = 'buy') AS n_buys,
        COUNT(*) FILTER (WHERE side = 'sell') AS n_sells
    FROM windowed
    GROUP BY 1, 2, 3
)

SELECT
    label,
    CAST(token AS VARCHAR) AS token,
    bucket_ts,
    n_trades,
    vol_usd,
    px_raw_close,
    px_raw_vwap,
    px_close,
    px_raw_sell_close,
    px_raw_buy_close,
    n_buys,
    n_sells
FROM bucketed
ORDER BY label, token, bucket_ts
