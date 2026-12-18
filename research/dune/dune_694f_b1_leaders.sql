-- 694f leader book, one block back.
-- Copier 0x694F2e194929Ac94eB379368eb6f4CD7452994A0. Do not roster it.
--
-- For every meme token 694f receives, credit wallets that received that
-- same token in the previous block (d = 1) or the same block (d = 0).
-- d = 1 over and over is a leader. d = 0 over and over is a peer copier.
--
-- Read three numbers, repeated on every row:
--   bot_tokens             distinct memes 694f bought in the window
--   explained_any          of those, how many had SOME non-router wallet at d = 1
--   explained_by_leaders   of those, how many had a graded leader at d = 1
-- The book is done when explained_by_leaders is close to explained_any.
-- A low explained_any means the prior buyer is a skipped router/contract,
-- or the lead is two blocks back — second pass, not a longer window.
--
-- role = leader   matched >= 8, >= 70% exactly one block earlier, same-block < 40%
-- role = peer     matched >= 8, same-block >= 90% (39e47, 9c7769). Do not roster.
-- role = watch    matched >= 3 and >= 90% one block earlier. Quiet desks land here.
--                 Grade them on their own tape before calling them a desk.
-- twins           leaders/watches sharing >= 90% of the smaller token set. One desk.
-- follow_pct     of THAT wallet's memes, how often 694f buys the next block.
--                 Selective copiers are low here and still real. Purity (n1_pct) is the test.
-- is_contract    creation trace. A contract with leader-grade purity is a desk.
--
-- Tags are labels only. They do not filter.
-- Timeout: change both INTERVAL '7' DAY to '3'.
-- Too few quiet names: change watch's matched >= 3 to >= 2.

WITH
bounds AS (
    SELECT CURRENT_TIMESTAMP - INTERVAL '7' DAY AS start_ts
),

quotes AS (
    SELECT addr FROM (
        VALUES
            (0x0bd7d308f8e1639fab988df18a8011f41eacad73),
            (0x5fc5360d0400a0fd4f2af552add042d716f1d168),
            (0x0000000000000000000000000000000000000000)
    ) AS t(addr)
),

skip_addr AS (
    SELECT addr FROM (
        VALUES
            (0x694F2e194929Ac94eB379368eb6f4CD7452994A0), -- 694f
            (0x5e67a2cfb439dd132b2dbcf5836fca5d335fabf4), -- helper
            (0x8366a39cc670b4001a1121b8f6a443a643e40951), -- pool manager
            (0x65050a9b7e5075a2ba5ced7b1b64ee66262c40dc), -- gmgn
            (0x8876789976decbfcbbbe364623c63652db8c0904), -- ur
            (0x53bf6b0684ec7ef91e1387da3d1a1769bc5a6f77), -- ur2
            (0xed090594a014208a177bb23fbb921aa3997eb1f9), -- x39
            (0x6dbac9160fae84acf9be1088821604e90f3a8970),
            (0x1319402928807ca1188014bd55f43c63eb794f2d),
            (0xe492912f37c2a4eca45d42dc67548f4c6cd7ce2b),
            (0xcaf681a66d020601342297493863e78c959e5cb2),
            (0x56b2e2ee0487223663b458cf3492bccbe04536f2),
            (0xe5e702641ea86f4ae6cc3cdaed2b886f976be044)
    ) AS t(addr)
),

known AS (
    SELECT addr, tag FROM (
        VALUES
            (0x9d34151abe8d1594e74f463d350840119ab0689b, '9d34'),
            (0x4d9644d05fe2123b4eafa8d7fd31b0ea430726f3, '4d96'),
            (0xffe50d0914f9bdebb2e431886ca196086ac41ecf, 'ffe50'),
            (0x2fd1887e5d99014cb0b8884f06560ed20d65003d, 'pitch'),
            (0xd24b0d008ea29ef7352dacd29650fa1cba1f1142, 'd24b'),
            (0x3475831749ea6c9992e638d01427453b9cc83a12, '347583'),
            (0x40e56fa7759c1bdc67764fcd76c8ee7bc9486c08, '40e5'),
            (0x3a1345bc81e8479438234826f52e885f6817e4ef, '3a13'),
            (0xa64c6369c0d4c61aeee1f8997bcfb4022f2c614b, 'a64c63'),
            (0xca1a2fb7f3179d887504966b25d1606978adcd42, 'ca1a2f'),
            (0x82e159d63e585067e9fa3a4bba7d992fbc667751, '82e159'),
            (0x2989a8202739172cd32ee3e0ebf8f92ee8b931c6, '2989a8'),
            (0x2ce9d43d1cba6ae31d7f07bfe0098dfa2d833373, 'rob026'),
            (0xf0f8a6479a428edd0eab965e624800585b62972c, '0xxxmm'),
            (0x39e47b4bfe4639f258c8e9e3e30982a30cf9b031, '39e47-peer'),
            (0x9c7769b47d70299d7b843593a35f362d9242d075, '9c7769-peer')
    ) AS t(addr, tag)
),

-- Every meme receipt. One row per 694f tx + token.
bot_buys AS (
    SELECT
        t.evt_tx_hash AS tx,
        t.contract_address AS token,
        MIN(t.evt_block_number) AS blk
    FROM erc20_robinhood.evt_Transfer t
    CROSS JOIN bounds b
    WHERE t.evt_block_time >= b.start_ts
      AND t."to" = 0x694F2e194929Ac94eB379368eb6f4CD7452994A0
      AND t.contract_address NOT IN (SELECT addr FROM quotes)
    GROUP BY 1, 2
),

-- First entry per token. Coverage is measured on this, not on later adds.
firsts AS (
    SELECT token, MIN(blk) AS blk
    FROM bot_buys
    GROUP BY 1
),

want_blocks AS (
    SELECT DISTINCT blk FROM bot_buys
    UNION
    SELECT DISTINCT blk - 1 FROM bot_buys
),

-- Recipients of a 694f token in the buy block or the block before it.
touch AS (
    SELECT
        b.tx,
        b.token,
        b.blk AS bot_blk,
        t."to" AS wallet,
        b.blk - t.evt_block_number AS d
    FROM bot_buys b
    INNER JOIN erc20_robinhood.evt_Transfer t
        ON t.contract_address = b.token
       AND t.evt_block_number BETWEEN b.blk - 1 AND b.blk
    CROSS JOIN bounds bo
    WHERE t.evt_block_time >= bo.start_ts - INTERVAL '1' HOUR
      AND t.evt_block_number IN (SELECT blk FROM want_blocks)
      AND t.contract_address IN (SELECT DISTINCT token FROM bot_buys)
      AND t."to" NOT IN (SELECT addr FROM skip_addr)
      AND t.contract_address NOT IN (SELECT addr FROM quotes)
),

-- One credit per 694f buy. Earliest receipt wins, so a wallet already in
-- at d = 1 is not also counted as a same-block peer on that buy.
hits AS (
    SELECT tx, token, bot_blk, wallet, MIN(d) AS d
    FROM touch
    GROUP BY 1, 2, 3, 4
),

scored AS (
    SELECT
        wallet,
        COUNT(*) AS matched,
        COUNT(DISTINCT token) AS n_tokens,
        SUM(CASE WHEN d = 0 THEN 1 ELSE 0 END) AS n0,
        SUM(CASE WHEN d = 1 THEN 1 ELSE 0 END) AS n1,
        ROUND(100.0 * SUM(CASE WHEN d = 1 THEN 1 ELSE 0 END)
              / NULLIF(COUNT(*), 0), 1) AS n1_pct,
        ROUND(100.0 * SUM(CASE WHEN d = 0 THEN 1 ELSE 0 END)
              / NULLIF(COUNT(*), 0), 1) AS n0_pct
    FROM hits
    GROUP BY 1
    HAVING COUNT(*) >= 3
),

graded AS (
    SELECT
        s.*,
        CASE
            WHEN s.matched >= 8 AND s.n0_pct >= 90 THEN 'peer'
            WHEN s.matched >= 8 AND s.n1_pct >= 70 AND s.n0_pct < 40 THEN 'leader'
            WHEN s.n1_pct >= 90 AND s.n0_pct < 20 THEN 'watch'
            ELSE 'mixed'
        END AS role
    FROM scored s
),

-- Follow rate only for wallets already worth a second scan.
their AS (
    SELECT
        t."to" AS wallet,
        t.contract_address AS token,
        MIN(t.evt_block_number) AS blk
    FROM erc20_robinhood.evt_Transfer t
    INNER JOIN graded g
        ON g.wallet = t."to"
       AND g.matched >= 8
    CROSS JOIN bounds b
    WHERE t.evt_block_time >= b.start_ts
      AND t.contract_address NOT IN (SELECT addr FROM quotes)
    GROUP BY 1, 2
),

follow AS (
    SELECT
        th.wallet,
        COUNT(*) AS their_tokens,
        COUNT(bb.token) AS followed
    FROM their th
    LEFT JOIN (
        SELECT DISTINCT token, blk FROM bot_buys
    ) bb
        ON bb.token = th.token
       AND bb.blk = th.blk + 1
    GROUP BY 1
),

share AS (
    SELECT
        a.wallet AS w1,
        b.wallet AS w2,
        COUNT(*) AS shared
    FROM (SELECT DISTINCT wallet, token FROM hits WHERE d = 1) a
    INNER JOIN (SELECT DISTINCT wallet, token FROM hits WHERE d = 1) b
        ON a.token = b.token
       AND a.wallet < b.wallet
    INNER JOIN graded g1
        ON g1.wallet = a.wallet
       AND g1.role IN ('leader', 'watch')
    INNER JOIN graded g2
        ON g2.wallet = b.wallet
       AND g2.role IN ('leader', 'watch')
    GROUP BY 1, 2
),

twin AS (
    SELECT s.w1, s.w2
    FROM share s
    INNER JOIN graded a ON a.wallet = s.w1
    INNER JOIN graded b ON b.wallet = s.w2
    WHERE s.shared * 1.0 / LEAST(a.n_tokens, b.n_tokens) >= 0.90
),

twin_list AS (
    SELECT
        wallet,
        ARRAY_JOIN(ARRAY_AGG(CAST(other AS VARCHAR) ORDER BY CAST(other AS VARCHAR)), ',') AS twins
    FROM (
        SELECT w1 AS wallet, w2 AS other FROM twin
        UNION ALL
        SELECT w2, w1 FROM twin
    ) u
    GROUP BY 1
),

cov AS (
    SELECT
        (SELECT COUNT(*) FROM firsts) AS bot_tokens,
        (SELECT COUNT(*) FROM bot_buys) AS bot_buys,
        (
            SELECT COUNT(*)
            FROM firsts f
            WHERE EXISTS (
                SELECT 1
                FROM hits h
                WHERE h.token = f.token
                  AND h.bot_blk = f.blk
                  AND h.d = 1
            )
        ) AS explained_any,
        (
            SELECT COUNT(*)
            FROM firsts f
            WHERE EXISTS (
                SELECT 1
                FROM hits h
                INNER JOIN graded g
                    ON g.wallet = h.wallet
                   AND g.role = 'leader'
                WHERE h.token = f.token
                  AND h.bot_blk = f.blk
                  AND h.d = 1
            )
        ) AS explained_by_leaders
)

SELECT
    COALESCE(k.tag, '') AS tag,
    g.role,
    CAST(g.wallet AS VARCHAR) AS wallet,
    g.matched,
    g.n_tokens,
    g.n0,
    g.n1,
    g.n1_pct,
    g.n0_pct,
    f.their_tokens,
    ROUND(100.0 * f.followed / NULLIF(f.their_tokens, 0), 1) AS follow_pct,
    CASE
        WHEN EXISTS (
            SELECT 1
            FROM robinhood.creation_traces ct
            WHERE ct.address = g.wallet
        ) THEN 1
        ELSE 0
    END AS is_contract,
    COALESCE(tl.twins, '') AS twins,
    c.bot_tokens,
    c.bot_buys,
    c.explained_any,
    c.explained_by_leaders
FROM graded g
CROSS JOIN cov c
LEFT JOIN known k ON k.addr = g.wallet
LEFT JOIN follow f ON f.wallet = g.wallet
LEFT JOIN twin_list tl ON tl.wallet = g.wallet
WHERE g.role IN ('leader', 'peer', 'watch')
   OR g.matched >= 8
ORDER BY
    CASE g.role WHEN 'leader' THEN 0 WHEN 'watch' THEN 1 WHEN 'mixed' THEN 2 ELSE 3 END,
    g.n1 DESC
