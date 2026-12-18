#!/bin/bash
# Take-profit (TP1_MULT) tuning analysis over closed positions.
#
# WHY THIS EXISTS: the pre-2026-07-13 burn-in is unusable for tuning TP1 —
# ~50% of exits were the `rug_liquidity` false-positive (docs/BUGS.md #1), which
# force-closed positions EARLY and so truncated their observed peaks downward.
# Any TP analysis over that data is biased toward a lower TP1. This script
# therefore defaults to only positions opened AFTER the bug #1 fix went live
# (commit 0f3ac70, deployed ~2026-07-13 16:44 UTC), so peaks aren't truncated.
#
# Run it on the box (has the db container). Locally that's:
#   cd /opt/radar && ./deploy/analyze-tp.sh
# Or from a workstation with AWS creds, via SSM:
#   aws ssm send-command --region us-east-1 --instance-ids "$INSTANCE_ID" \
#     --document-name AWS-RunShellScript \
#     --parameters '{"commands":["cd /opt/radar && ./deploy/analyze-tp.sh"]}'
#
# Optional arg: the "clean data since" cutoff (any psql-parseable timestamptz).
# Pass 'epoch' to analyze ALL history (contaminated — for comparison only).
#
# CAVEAT: we store entry/peak/exit prices but NOT the full price path, so this
# does NOT simulate a new TP policy tick-by-tick. It gives the descriptive
# signal that actually informs the TP1 decision: how high positions really peak
# (once no longer cut short), how often each candidate rung is reached, and the
# "gave it back" rate (peaked up, closed down) that a lower TP1 + earlier
# trailing-stop arm would target. Decide TP1 from these, not a false precision.
set -euo pipefail
cd "$(dirname "$0")/.."

SINCE="${1:-2026-07-13 16:44:00+00}"
echo "TP analysis over closed positions opened since: ${SINCE}"
echo "(pass a different timestamp as \$1, or 'epoch' for all history)"
echo

docker compose exec -T db psql -U radar -d radar -v since="${SINCE}" <<'SQL'
\pset null '·'
WITH base AS (
    SELECT id, mode, close_reason, ladder_stage,
           peak_price_weth / entry_price_weth              AS peak_mult,
           (weth_out / size_weth_in) - 1.0                 AS ret,
           opened_at
    FROM positions
    WHERE state = 'closed'
      AND entry_price_weth > 0
      AND peak_price_weth IS NOT NULL
      AND size_weth_in > 0
      AND opened_at >= :'since'::timestamptz
)
SELECT count(*) AS positions,
       count(*) FILTER (WHERE mode = 'paper') AS paper,
       count(*) FILTER (WHERE mode = 'live')  AS live,
       min(opened_at)::date AS first_open,
       max(opened_at)::date AS last_open
FROM base
\gset

\echo '=== SAMPLE ==='
SELECT :positions AS positions, :paper AS paper, :live AS live;

\echo ''
\echo '=== PEAK MULTIPLE DISTRIBUTION ==='
WITH base AS (
    SELECT peak_price_weth / entry_price_weth AS peak_mult
    FROM positions
    WHERE state='closed' AND entry_price_weth>0 AND peak_price_weth IS NOT NULL
      AND size_weth_in>0 AND opened_at >= :'since'::timestamptz)
SELECT round(percentile_cont(0.25) WITHIN GROUP (ORDER BY peak_mult)::numeric,2) AS p25,
       round(percentile_cont(0.50) WITHIN GROUP (ORDER BY peak_mult)::numeric,2) AS median,
       round(percentile_cont(0.75) WITHIN GROUP (ORDER BY peak_mult)::numeric,2) AS p75,
       round(percentile_cont(0.90) WITHIN GROUP (ORDER BY peak_mult)::numeric,2) AS p90,
       round(max(peak_mult)::numeric,1) AS max
FROM base;

\echo ''
\echo '=== CLOSE-REASON BREAKDOWN (median peak + mean realized return) ==='
WITH base AS (
    SELECT close_reason,
           peak_price_weth / entry_price_weth AS peak_mult,
           (weth_out / size_weth_in) - 1.0 AS ret
    FROM positions
    WHERE state='closed' AND entry_price_weth>0 AND peak_price_weth IS NOT NULL
      AND size_weth_in>0 AND opened_at >= :'since'::timestamptz)
SELECT coalesce(close_reason,'(none)') AS reason,
       count(*) AS n,
       round(percentile_cont(0.5) WITHIN GROUP (ORDER BY peak_mult)::numeric,2) AS median_peak,
       round((avg(ret)*100)::numeric,1) AS mean_ret_pct
FROM base GROUP BY close_reason ORDER BY n DESC;

\echo ''
\echo '=== TP1 CANDIDATE TABLE (reach rate + realized return of reachers) ==='
\echo '    reached  = # positions whose peak hit this rung (would arm the ladder + trailing)'
\echo '    mean_ret = mean realized return of those reachers under the CURRENT policy'
WITH base AS (
    SELECT peak_price_weth / entry_price_weth AS peak_mult,
           (weth_out / size_weth_in) - 1.0 AS ret
    FROM positions
    WHERE state='closed' AND entry_price_weth>0 AND peak_price_weth IS NOT NULL
      AND size_weth_in>0 AND opened_at >= :'since'::timestamptz)
SELECT t.thr AS tp1_x,
       count(*) FILTER (WHERE b.peak_mult >= t.thr) AS reached,
       round(100.0*count(*) FILTER (WHERE b.peak_mult>=t.thr)/nullif(count(*),0),1) AS pct_reached,
       round((avg(b.ret) FILTER (WHERE b.peak_mult>=t.thr)*100)::numeric,1) AS mean_ret_reachers_pct
FROM base b CROSS JOIN (VALUES (1.25),(1.5),(1.75),(2.0),(3.0),(5.0)) AS t(thr)
GROUP BY t.thr ORDER BY t.thr;

\echo ''
\echo "=== 'GAVE IT BACK' (peaked >=1.5x but closed NEGATIVE) ==="
\echo '    the #295-style round-trip a lower TP1 + earlier trailing arm would target'
WITH base AS (
    SELECT peak_price_weth / entry_price_weth AS peak_mult,
           (weth_out / size_weth_in) - 1.0 AS ret
    FROM positions
    WHERE state='closed' AND entry_price_weth>0 AND peak_price_weth IS NOT NULL
      AND size_weth_in>0 AND opened_at >= :'since'::timestamptz)
SELECT count(*) FILTER (WHERE peak_mult>=1.5) AS peaked_ge_1_5x,
       count(*) FILTER (WHERE peak_mult>=1.5 AND ret<0) AS of_which_closed_negative,
       round(100.0*count(*) FILTER (WHERE peak_mult>=1.5 AND ret<0)
             / nullif(count(*) FILTER (WHERE peak_mult>=1.5),0),0) AS pct,
       round((avg(ret) FILTER (WHERE peak_mult>=1.5 AND ret<0)*100)::numeric,0) AS mean_ret_of_those_pct
FROM base;
SQL
