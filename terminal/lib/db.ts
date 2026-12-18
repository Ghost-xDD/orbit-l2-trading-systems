import { Pool } from "pg";

const globalForDb = globalThis as unknown as { __radarPool?: Pool };
export const db =
  globalForDb.__radarPool ?? new Pool({ connectionString: process.env.DATABASE_URL });
if (process.env.NODE_ENV !== "production") globalForDb.__radarPool = db;

export type FilterValue = "all" | "passed" | "rejected" | "pending" | "copytrade";

export type ScannerRow = {
  token_address: string;
  pool_address: string;
  detected_at: string;
  passed: boolean | null;
  reject_reason: string | null;
  haircut_bps: number | null;
  score: number | null;
  buyer_count: number | null;
  buyers_per_min: number | null;
  buy_sell_ratio: number | null;
  top10_pct: number | null;
  liquidity_growing: boolean | null;
  pool_supply_pct_at_gate: number | null;
  /** `true` for a `copytrade::resolve_launch`-synthesized row (`launch_block
   * = 0`, never a real block number — see that function's doc comment),
   * `false` for a genuine scanner `PoolCreated` detection. Copytrade rows
   * never go through the safety gate/scorer at all, so `passed`/`score` etc.
   * stay permanently NULL for them — NOT "still pending". */
  is_copytrade: boolean;
};

export type ScannerResult = {
  rows: ScannerRow[];
  total: number;
  passed: number;
  rejected: number;
  pending: number;
  copytrade: number;
};

function filterClause(filter: FilterValue): string {
  // Excludes `is_copytrade` rows from every gate-verdict filter (they never
  // get a `safety_verdicts` row, so they'd otherwise sit in "pending"
  // forever) — those rows only ever show up under "All" or "Copytrade".
  if (filter === "passed")    return "AND v.passed = true";
  if (filter === "rejected")  return "AND v.passed = false";
  if (filter === "pending")   return "AND v.passed IS NULL AND l.launch_block <> 0";
  if (filter === "copytrade") return "AND l.launch_block = 0";
  return "";
}

export async function latestScanner(
  page = 1,
  pageSize = 25,
  filter: FilterValue = "all",
): Promise<ScannerResult> {
  const offset = (page - 1) * pageSize;
  const extra = filterClause(filter);

  const [{ rows: countRows }, { rows }] = await Promise.all([
    // total matching the current filter + summary counts for the stats bar
    db.query<{ total: string; passed: string; rejected: string; pending: string; copytrade: string }>(`
      SELECT
        COUNT(*)                                                                  AS total,
        COUNT(*) FILTER (WHERE v.passed = true)                                  AS passed,
        COUNT(*) FILTER (WHERE v.passed = false)                                 AS rejected,
        COUNT(*) FILTER (WHERE v.passed IS NULL AND l.launch_block <> 0)         AS pending,
        COUNT(*) FILTER (WHERE l.launch_block = 0)                               AS copytrade
      FROM launches l
      LEFT JOIN LATERAL (
        SELECT passed FROM safety_verdicts
        WHERE token_address = l.token_address ORDER BY checked_at DESC LIMIT 1
      ) v ON true
      WHERE l.detected_at > now() - interval '24 hours'
      ${extra}
    `),

    db.query<ScannerRow>(`
      SELECT
        l.token_address, l.pool_address, l.detected_at,
        v.passed, v.reject_reason, v.haircut_bps::float8 AS haircut_bps,
        s.score, s.buyer_count,
        s.buyers_per_min, s.buy_sell_ratio,
        s.top10_pct::float8   AS top10_pct,
        s.liquidity_growing,
        s.pool_supply_pct_at_gate,
        (l.launch_block = 0) AS is_copytrade
      FROM launches l
      LEFT JOIN LATERAL (
        SELECT passed, reject_reason, haircut_bps
        FROM safety_verdicts
        WHERE token_address = l.token_address ORDER BY checked_at DESC LIMIT 1
      ) v ON true
      LEFT JOIN LATERAL (
        SELECT score, buyer_count, buyers_per_min, buy_sell_ratio,
               top10_pct::float8 AS top10_pct, liquidity_growing, pool_supply_pct_at_gate
        FROM scores
        WHERE token_address = l.token_address ORDER BY scored_at DESC LIMIT 1
      ) s ON true
      WHERE l.detected_at > now() - interval '24 hours'
      ${extra}
      ORDER BY l.detected_at DESC
      LIMIT $1 OFFSET $2
    `, [pageSize, offset]),
  ]);

  const c = countRows[0];
  return {
    rows,
    total:     parseInt(c.total),
    passed:    parseInt(c.passed),
    rejected:  parseInt(c.rejected),
    pending:   parseInt(c.pending),
    copytrade: parseInt(c.copytrade),
  };
}

export type TokenDetail = {
  token_address: string;
  pool_address: string;
  detected_at: string;
  passed: boolean | null;
  reject_reason: string | null;
  haircut_bps: number | null;
  scores: ScoreEntry[];
};

export type ScoreEntry = {
  score: number;
  explanation: string;
  scored_at: string;
  buyers_per_min: number | null;
  buy_sell_ratio: number | null;
  top10_pct: number | null;
  liquidity_growing: boolean | null;
  pool_supply_pct_at_gate: number | null;
  haircut_bps: number | null;
};

type BaseRow = {
  token_address: string;
  pool_address: string;
  detected_at: string;
  passed: boolean | null;
  reject_reason: string | null;
  haircut_bps: number | null;
};

export async function tokenDetail(address: string): Promise<TokenDetail | null> {
  const addr = address.toLowerCase();
  if (!/^0x[0-9a-f]{40}$/.test(addr)) return null;

  const [{ rows: base }, { rows: scores }] = await Promise.all([
    db.query<BaseRow>(`
      SELECT l.token_address, l.pool_address, l.detected_at,
             v.passed, v.reject_reason, v.haircut_bps::float8 AS haircut_bps
      FROM launches l
      LEFT JOIN LATERAL (
        SELECT passed, reject_reason, haircut_bps::float8 AS haircut_bps
        FROM safety_verdicts
        WHERE token_address = l.token_address ORDER BY checked_at DESC LIMIT 1
      ) v ON true
      WHERE l.token_address = $1
    `, [addr]),

    db.query<ScoreEntry>(`
      SELECT score, explanation, scored_at,
             buyers_per_min, buy_sell_ratio,
             top10_pct::float8 AS top10_pct,
             liquidity_growing, pool_supply_pct_at_gate,
             haircut_bps::float8 AS haircut_bps
      FROM scores
      WHERE token_address = $1
      ORDER BY scored_at ASC
    `, [addr]),
  ]);

  if (base.length === 0) return null;
  return { ...base[0], scores };
}

export type PositionRow = {
  id: number;
  token_address: string;
  mode: string; // 'paper' | 'live'
  state: string;
  entry_price_weth: number;
  size_tokens: number;
  size_weth_in: number;
  weth_out: number;
  gas_weth_total: number;
  ladder_stage: number;
  close_reason: string | null;
  opened_at: string;
  closed_at: string | null;
  entry_score: number | null;
  /** Roster wallet that triggered this entry (`positions.entry_leader`),
   * `null` for the scanner pipeline's own auto/manual/confirm-mode entries.
   * Answers "was this paper position a copy, or the old scanner flow?"
   * directly from the Executor table, not just the Leaders panel's
   * per-leader aggregate. */
  entry_leader: string | null;
  /** Current roster handle for `entry_leader`, if it's still in the roster
   * — `null` if the leader was since removed (see `Store::delete_leader`'s
   * doc comment: removal never clears this attribution), in which case the
   * UI falls back to the raw address. */
  entry_leader_handle: string | null;
  /** Best-effort ERC-20 / GMGN symbol from `launches.token_symbol`. */
  token_symbol: string | null;
  /** Execution venue: `"v3"` | `"v4"` (and any future route labels). */
  route_venue: string;
};

export type ModeStats = {
  open: number;
  closed: number;
  rugs: number;
  realizedPnlWeth: number;
};

export type PositionMode = "live" | "paper";

export type PositionsForModeResult = {
  rows: PositionRow[];
  stats: ModeStats;
  total: number;
};

const EMPTY_MODE_STATS: ModeStats = { open: 0, closed: 0, rugs: 0, realizedPnlWeth: 0 };

/**
 * Everything opened before the copytrade pivot's production deploy
 * (2026-07-24, see docs/DEPLOYMENT.md) is the old scanner-era experiment —
 * excluded from the Executor tab entirely (list + stats, live and paper)
 * per operator request, non-destructively: rows stay in the DB untouched,
 * just filtered out of this query. Bump/remove this if that data is ever
 * wanted back.
 */
const COPYTRADE_PIVOT_AT = "2026-07-24T00:45:00Z";

/** Current operator control state (`core`'s single-row `control` table), for the mode/kill badge. */
export async function currentControl(): Promise<{
  mode: string;
  killed: boolean;
  copy_allow_v4: boolean;
  copy_allow_v2: boolean;
  float_rebalance_enabled: boolean;
  copy_solo_enabled: boolean;
  copy_cluster_enabled: boolean;
  copy_fast_path: boolean;
}> {
  const { rows } = await db.query<{
    mode: string;
    killed: boolean;
    copy_allow_v4: boolean;
    copy_allow_v2: boolean;
    float_rebalance_enabled: boolean;
    copy_solo_enabled: boolean;
    copy_cluster_enabled: boolean;
    copy_fast_path: boolean;
  }>(
    `SELECT mode, killed, copy_allow_v4, copy_allow_v2, float_rebalance_enabled,
            copy_solo_enabled, copy_cluster_enabled, copy_fast_path
     FROM control LIMIT 1`,
  );
  return (
    rows[0] ?? {
      mode: "paper",
      killed: false,
      copy_allow_v4: false,
      copy_allow_v2: false,
      float_rebalance_enabled: false,
      copy_solo_enabled: true,
      copy_cluster_enabled: false,
      copy_fast_path: false,
    }
  );
}

/**
 * Positions scoped to a single mode ('live' or 'paper'), paginated — the
 * Executor tab's mode dropdown selects which of these two calls runs.
 * Replaces the old blended `tradingActivity()` (which showed paper+live
 * side by side, hard-capped at 30 rows): "live and paper shouldn't display
 * side by side, a dropdown should control the view." No time window here —
 * pagination is the mechanism for browsing further back. Gas is subtracted
 * from realized PnL (`orders.gas_weth`, NULL for paper) so a live row's
 * stats reflect the honest net, not just the swap delta.
 *
 * Includes V3 and V4 rows from the shared `positions` table (C0 /
 * migration `0029`). The Executor UI badges `route_venue` so live V4 is
 * not mistaken for V3.
 */
export async function positionsForMode(
  mode: PositionMode,
  page = 1,
  pageSize = 25,
): Promise<PositionsForModeResult> {
  const offset = (page - 1) * pageSize;

  const [{ rows: summaryRows }, { rows }] = await Promise.all([
    db.query<{
      total: string;
      open: string;
      closed: string;
      rugs: string;
      realized_pnl_weth: number;
    }>(`
      SELECT
        COUNT(*) AS total,
        COUNT(*) FILTER (WHERE p.state <> 'closed') AS open,
        COUNT(*) FILTER (WHERE p.state = 'closed') AS closed,
        COUNT(*) FILTER (
          WHERE p.state = 'closed' AND p.close_reason IN ('rug_sim', 'rug_liquidity')
        ) AS rugs,
        COALESCE(SUM(
          CASE WHEN p.state = 'closed'
            THEN p.weth_out - p.size_weth_in - COALESCE(g.gas_weth_total, 0)
            ELSE 0
          END
        ), 0)::float8 AS realized_pnl_weth
      FROM positions p
      LEFT JOIN LATERAL (
        SELECT SUM(gas_weth) AS gas_weth_total FROM orders WHERE position_id = p.id
      ) g ON true
      WHERE p.mode = $1 AND p.opened_at >= $2
    `, [mode, COPYTRADE_PIVOT_AT]),

    db.query<PositionRow>(`
      SELECT
        p.id, p.token_address, p.mode, p.state,
        p.entry_price_weth::float8 AS entry_price_weth,
        p.size_tokens::float8 AS size_tokens,
        p.size_weth_in::float8 AS size_weth_in,
        p.weth_out::float8 AS weth_out,
        COALESCE(g.gas_weth_total, 0)::float8 AS gas_weth_total,
        p.ladder_stage, p.close_reason, p.opened_at, p.closed_at,
        s.score AS entry_score,
        p.entry_leader, ld.handle AS entry_leader_handle,
        l.token_symbol,
        p.route_venue
      FROM positions p
      LEFT JOIN LATERAL (
        SELECT score
        FROM scores
        WHERE token_address = p.token_address
          AND scored_at <= p.opened_at
        ORDER BY scored_at DESC
        LIMIT 1
      ) s ON true
      LEFT JOIN LATERAL (
        SELECT SUM(gas_weth) AS gas_weth_total FROM orders WHERE position_id = p.id
      ) g ON true
      LEFT JOIN leaders ld ON ld.address = p.entry_leader
      LEFT JOIN launches l ON l.token_address = p.token_address
      WHERE p.mode = $1 AND p.opened_at >= $2
      ORDER BY p.opened_at DESC
      LIMIT $3 OFFSET $4
    `, [mode, COPYTRADE_PIVOT_AT, pageSize, offset]),
  ]);

  const s = summaryRows[0];
  return {
    // `p.id` is `bigint` in Postgres — `pg` returns bigint columns as
    // strings (can't safely fit in a JS `number` in general), so despite the
    // `PositionRow` type saying `number`, `p.id` comes back a `string` here
    // at runtime. Coerced back to `number` at this one boundary (same
    // `parseInt`-at-the-edge convention as the `total`/`stats` counts right
    // below) so every downstream consumer — notably `ExecutorView`'s
    // force-close button, which sends `position_id` on to
    // `/api/admin/force-close`'s `typeof body.position_id === "number"`
    // check — gets the real type it was promised, not a string that fails
    // that guard.
    rows: rows.map((r) => ({ ...r, id: Number(r.id) })),
    total: s ? parseInt(s.total) : 0,
    stats: s
      ? {
          open: parseInt(s.open),
          closed: parseInt(s.closed),
          rugs: parseInt(s.rugs),
          realizedPnlWeth: s.realized_pnl_weth,
        }
      : EMPTY_MODE_STATS,
  };
}

// ── Leader scoreboard (dashboard redesign P1, 2026-07-26 plan) ──────────────
//
// Pure aggregation over data core already records — no core/Rust changes.
// Same direct-Postgres-read pattern as `latestScanner`/`positionsForMode`
// above, joining `leaders` × `leader_trades` × `positions`. Answers "is this
// leader making us money, at what size" — the view that didn't exist before.

export type LeaderScoreboardRow = {
  address: string;
  handle: string;
  enabled: boolean;
  size_weth: number;
  exit_mode: string;
  /** 7-day copy funnel: every observed buy from this leader → passed
   * dust/MC classification → got a position or confirm-mode proposal →
   * actually has an open/closed position. */
  seen_7d: number;
  actionable_7d: number;
  copied_7d: number;
  filled_7d: number;
  avg_slippage_bps: number | null;
  median_latency_ms: number | null;
  open_positions: number;
  capital_deployed_weth: number;
  closed_all: number;
  wins_all: number;
  pnl_24h_weth: number;
  pnl_7d_weth: number;
  pnl_all_weth: number;
  live_positions: number;
  paper_positions: number;
};

/** One row per roster leader (enabled and disabled — a disabled leader's
 * history shouldn't just vanish from the scoreboard). Gas is subtracted from
 * realized PnL for live legs (`orders.gas_weth`), same convention as
 * `positionsForMode`. */
export async function leaderScoreboard(): Promise<LeaderScoreboardRow[]> {
  const { rows } = await db.query<LeaderScoreboardRow>(`
    SELECT
      l.address, l.handle, l.enabled,
      l.size_weth::float8 AS size_weth, l.exit_mode,
      COALESCE(lt.seen_7d, 0)::int AS seen_7d,
      COALESCE(lt.actionable_7d, 0)::int AS actionable_7d,
      COALESCE(lt.copied_7d, 0)::int AS copied_7d,
      COALESCE(lt.filled_7d, 0)::int AS filled_7d,
      lt.avg_slippage_bps,
      lt.median_latency_ms,
      COALESCE(p.open_positions, 0)::int AS open_positions,
      COALESCE(p.capital_deployed_weth, 0) AS capital_deployed_weth,
      COALESCE(p.closed_all, 0)::int AS closed_all,
      COALESCE(p.wins_all, 0)::int AS wins_all,
      COALESCE(p.pnl_24h, 0) AS pnl_24h_weth,
      COALESCE(p.pnl_7d, 0) AS pnl_7d_weth,
      COALESCE(p.pnl_all, 0) AS pnl_all_weth,
      COALESCE(p.live_positions, 0)::int AS live_positions,
      COALESCE(p.paper_positions, 0)::int AS paper_positions
    FROM leaders l
    LEFT JOIN LATERAL (
      SELECT
        count(*) FILTER (WHERE side = 'buy') AS seen_7d,
        count(*) FILTER (WHERE side = 'buy' AND actionable) AS actionable_7d,
        count(*) FILTER (
          WHERE side = 'buy' AND (position_id IS NOT NULL OR pending_entry_id IS NOT NULL)
        ) AS copied_7d,
        count(*) FILTER (WHERE side = 'buy' AND position_id IS NOT NULL) AS filled_7d,
        round(avg(slippage_bps) FILTER (WHERE side = 'buy' AND position_id IS NOT NULL)::numeric, 1)::float8
          AS avg_slippage_bps,
        round(
          percentile_cont(0.5) WITHIN GROUP (ORDER BY latency_ms)
            FILTER (WHERE side = 'buy' AND latency_ms IS NOT NULL)
        ::numeric, 0)::float8 AS median_latency_ms
      FROM leader_trades
      WHERE leader = l.address AND created_at > now() - interval '7 days'
    ) lt ON true
    LEFT JOIN LATERAL (
      SELECT
        count(*) FILTER (WHERE state <> 'closed') AS open_positions,
        COALESCE(sum(size_weth_in) FILTER (WHERE state <> 'closed'), 0)::float8 AS capital_deployed_weth,
        count(*) FILTER (WHERE state = 'closed') AS closed_all,
        count(*) FILTER (WHERE state = 'closed' AND net_pnl > 0) AS wins_all,
        COALESCE(sum(net_pnl) FILTER (WHERE state = 'closed' AND opened_at > now() - interval '24 hours'), 0)::float8
          AS pnl_24h,
        COALESCE(sum(net_pnl) FILTER (WHERE state = 'closed' AND opened_at > now() - interval '7 days'), 0)::float8
          AS pnl_7d,
        COALESCE(sum(net_pnl) FILTER (WHERE state = 'closed'), 0)::float8 AS pnl_all,
        count(*) FILTER (WHERE mode = 'live') AS live_positions,
        count(*) FILTER (WHERE mode = 'paper') AS paper_positions
      FROM (
        SELECT pos.state, pos.mode, pos.opened_at, pos.size_weth_in::float8 AS size_weth_in,
               (pos.weth_out::float8 - pos.size_weth_in::float8 - COALESCE(g.gas_weth_total, 0)) AS net_pnl
        FROM positions pos
        LEFT JOIN LATERAL (
          SELECT SUM(gas_weth) AS gas_weth_total FROM orders WHERE position_id = pos.id
        ) g ON true
        WHERE pos.entry_leader = l.address
      ) pos
    ) p ON true
    ORDER BY l.enabled DESC, l.handle
  `);
  return rows;
}

export type CopyMissReason = { gate_reason: string; n: number };

/** Top reasons enabled leaders' observed buys never became a position, 7-day
 * window — the "why are we missing trades" half of the copy funnel. */
export async function copyMissReasons(limit = 8): Promise<CopyMissReason[]> {
  const { rows } = await db.query<{ gate_reason: string; n: string }>(
    `
    SELECT COALESCE(NULLIF(lt.gate_reason, ''), '(actionable, no position yet)') AS gate_reason,
           count(*) AS n
    FROM leader_trades lt
    JOIN leaders l ON l.address = lt.leader
    WHERE l.enabled AND lt.side = 'buy' AND lt.position_id IS NULL
      AND lt.created_at > now() - interval '7 days'
    GROUP BY 1
    ORDER BY n DESC
    LIMIT $1
  `,
    [limit],
  );
  return rows.map((r) => ({ gate_reason: r.gate_reason, n: parseInt(r.n) }));
}

/** Window for the Latency tab aggregates. */
export type LatencyWindow = "24h" | "7d";

export type LatencySourceMix = {
  source: string;
  n: number;
  pct: number;
};

export type LatencySourceStats = {
  source: string;
  n: number;
  p50_latency_ms: number | null;
  p90_latency_ms: number | null;
  p50_receipt_ms: number | null;
  p90_receipt_ms: number | null;
  p50_sim_ms: number | null;
  p90_sim_ms: number | null;
  p50_tx_sent_ms: number | null;
  p90_tx_sent_ms: number | null;
  p50_broadcast_ms: number | null;
  p90_broadcast_ms: number | null;
  p50_slippage_bps: number | null;
  p90_slippage_bps: number | null;
};

export type LatencyRecentTrade = {
  id: number;
  created_at: string;
  leader_handle: string | null;
  leader: string;
  token: string;
  token_symbol: string | null;
  side: string;
  detect_source: string;
  latency_ms: number | null;
  ws_to_receipt_ms: number | null;
  ws_to_sim_ms: number | null;
  ws_to_tx_sent_ms: number | null;
  /** Feed → buy broadcast (fast path); null on receipt-based entries. */
  ws_to_broadcast_ms: number | null;
  slippage_bps: number | null;
  actionable: boolean;
  gate_reason: string | null;
  position_id: number | null;
  venue: string | null;
};

export type CopyLatencyTelemetry = {
  window: LatencyWindow;
  /** False until migration `0039` has been applied. */
  detect_source_ready: boolean;
  buy_count: number;
  source_mix: LatencySourceMix[];
  by_source: LatencySourceStats[];
  overall: LatencySourceStats;
  recent: LatencyRecentTrade[];
};

function latencyInterval(window: LatencyWindow): string {
  return window === "7d" ? "7 days" : "24 hours";
}

async function leaderTradesHasDetectSource(): Promise<boolean> {
  const { rows } = await db.query<{ ok: boolean }>(`
    SELECT EXISTS (
      SELECT 1 FROM information_schema.columns
      WHERE table_schema = 'public'
        AND table_name = 'leader_trades'
        AND column_name = 'detect_source'
    ) AS ok
  `);
  return Boolean(rows[0]?.ok);
}

function pctileExpr(col: string, p: number, extraFilter = ""): string {
  const filt = extraFilter ? ` AND (${extraFilter})` : "";
  return `round(
    percentile_cont(${p}) WITHIN GROUP (ORDER BY ${col})
      FILTER (WHERE ${col} IS NOT NULL${filt})
  ::numeric, 0)::float8`;
}

/** Copytrade latency aggregates for the dashboard Latency tab — detect_source
 * mix, timing percentiles, buy slippage by source, and a recent sample. */
export async function copyLatencyTelemetry(
  window: LatencyWindow = "24h",
): Promise<CopyLatencyTelemetry> {
  const interval = latencyInterval(window);
  const detect_source_ready = await leaderTradesHasDetectSource();
  const sourceExpr = detect_source_ready
    ? `COALESCE(NULLIF(lower(detect_source), ''), 'unknown')`
    : `'unknown'`;

  const [{ rows: mixRows }, { rows: bySourceRows }, { rows: overallRows }, { rows: recentRows }] =
    await Promise.all([
      db.query<{ source: string; n: string }>(`
        SELECT ${sourceExpr} AS source, count(*)::text AS n
        FROM leader_trades
        WHERE side = 'buy' AND created_at > now() - interval '${interval}'
        GROUP BY 1
        ORDER BY count(*) DESC
      `),
      db.query<Record<string, unknown>>(`
        SELECT
          ${sourceExpr} AS source,
          count(*)::int AS n,
          ${pctileExpr("latency_ms", 0.5, "latency_ms < 60000")} AS p50_latency_ms,
          ${pctileExpr("latency_ms", 0.9, "latency_ms < 60000")} AS p90_latency_ms,
          ${pctileExpr("ws_to_receipt_ms", 0.5)} AS p50_receipt_ms,
          ${pctileExpr("ws_to_receipt_ms", 0.9)} AS p90_receipt_ms,
          ${pctileExpr("ws_to_sim_ms", 0.5)} AS p50_sim_ms,
          ${pctileExpr("ws_to_sim_ms", 0.9)} AS p90_sim_ms,
          ${pctileExpr("ws_to_tx_sent_ms", 0.5)} AS p50_tx_sent_ms,
          ${pctileExpr("ws_to_tx_sent_ms", 0.9)} AS p90_tx_sent_ms,
          ${pctileExpr("ws_to_broadcast_ms", 0.5)} AS p50_broadcast_ms,
          ${pctileExpr("ws_to_broadcast_ms", 0.9)} AS p90_broadcast_ms,
          ${pctileExpr("slippage_bps", 0.5)} AS p50_slippage_bps,
          ${pctileExpr("slippage_bps", 0.9)} AS p90_slippage_bps
        FROM leader_trades
        WHERE side = 'buy' AND created_at > now() - interval '${interval}'
        GROUP BY 1
        ORDER BY count(*) DESC
      `),
      db.query<Record<string, unknown>>(`
        SELECT
          'all' AS source,
          count(*)::int AS n,
          ${pctileExpr("latency_ms", 0.5, "latency_ms < 60000")} AS p50_latency_ms,
          ${pctileExpr("latency_ms", 0.9, "latency_ms < 60000")} AS p90_latency_ms,
          ${pctileExpr("ws_to_receipt_ms", 0.5)} AS p50_receipt_ms,
          ${pctileExpr("ws_to_receipt_ms", 0.9)} AS p90_receipt_ms,
          ${pctileExpr("ws_to_sim_ms", 0.5)} AS p50_sim_ms,
          ${pctileExpr("ws_to_sim_ms", 0.9)} AS p90_sim_ms,
          ${pctileExpr("ws_to_tx_sent_ms", 0.5)} AS p50_tx_sent_ms,
          ${pctileExpr("ws_to_tx_sent_ms", 0.9)} AS p90_tx_sent_ms,
          ${pctileExpr("ws_to_broadcast_ms", 0.5)} AS p50_broadcast_ms,
          ${pctileExpr("ws_to_broadcast_ms", 0.9)} AS p90_broadcast_ms,
          ${pctileExpr("slippage_bps", 0.5)} AS p50_slippage_bps,
          ${pctileExpr("slippage_bps", 0.9)} AS p90_slippage_bps
        FROM leader_trades
        WHERE side = 'buy' AND created_at > now() - interval '${interval}'
      `),
      db.query<LatencyRecentTrade>(`
        SELECT
          lt.id,
          lt.created_at::text AS created_at,
          l.handle AS leader_handle,
          lt.leader,
          lt.token,
          NULLIF(la.token_symbol, '') AS token_symbol,
          lt.side,
          ${sourceExpr} AS detect_source,
          lt.latency_ms,
          lt.ws_to_receipt_ms,
          lt.ws_to_sim_ms,
          lt.ws_to_tx_sent_ms,
          lt.ws_to_broadcast_ms,
          lt.slippage_bps::float8 AS slippage_bps,
          lt.actionable,
          lt.gate_reason,
          lt.position_id,
          lt.venue
        FROM leader_trades lt
        LEFT JOIN leaders l ON l.address = lt.leader
        LEFT JOIN launches la ON la.token_address = lt.token
        WHERE lt.side = 'buy' AND lt.created_at > now() - interval '${interval}'
        ORDER BY lt.created_at DESC
        LIMIT 40
      `),
    ]);

  const buy_count = mixRows.reduce((acc, r) => acc + parseInt(r.n, 10), 0);
  const source_mix: LatencySourceMix[] = mixRows.map((r) => {
    const n = parseInt(r.n, 10);
    return {
      source: r.source,
      n,
      pct: buy_count > 0 ? (n / buy_count) * 100 : 0,
    };
  });

  const mapStats = (row: Record<string, unknown> | undefined): LatencySourceStats => ({
    source: String(row?.source ?? "all"),
    n: Number(row?.n ?? 0),
    p50_latency_ms: numOrNull(row?.p50_latency_ms),
    p90_latency_ms: numOrNull(row?.p90_latency_ms),
    p50_receipt_ms: numOrNull(row?.p50_receipt_ms),
    p90_receipt_ms: numOrNull(row?.p90_receipt_ms),
    p50_sim_ms: numOrNull(row?.p50_sim_ms),
    p90_sim_ms: numOrNull(row?.p90_sim_ms),
    p50_tx_sent_ms: numOrNull(row?.p50_tx_sent_ms),
    p90_tx_sent_ms: numOrNull(row?.p90_tx_sent_ms),
    p50_broadcast_ms: numOrNull(row?.p50_broadcast_ms),
    p90_broadcast_ms: numOrNull(row?.p90_broadcast_ms),
    p50_slippage_bps: numOrNull(row?.p50_slippage_bps),
    p90_slippage_bps: numOrNull(row?.p90_slippage_bps),
  });

  return {
    window,
    detect_source_ready,
    buy_count,
    source_mix,
    by_source: bySourceRows.map((r) => mapStats(r)),
    overall: mapStats(overallRows[0]),
    recent: recentRows,
  };
}

function numOrNull(v: unknown): number | null {
  if (v == null || v === "") return null;
  const n = typeof v === "number" ? v : Number(v);
  return Number.isFinite(n) ? n : null;
}
