use crate::execution::paper::Fill;
use crate::outcomes::{Outcome, OutcomeCandidate};
use crate::types::{
    ClusterEvent, ClusterEventFilter, ClusterParams, LeaderConfig, LeaderConfigEvent,
    LeaderTradeView, NewClusterEvent, NewLeaderTrade, NewOrder, PendingEntry, Position,
    PositionUpdate, RiskLimitsOverride, Score, TokenLaunch, V4PaperPosition, Verdict,
};
use crate::venues::route_plan::RoutePlanRecord;
use anyhow::Result;
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;

pub mod launchpad;

/// Row shape shared by every `pending_entries` read (`get_pending_entry`,
/// `list_pending_entries`, `decide_pending_entry`) — see
/// [`Store::pending_entry_from_row`]. The trailing 3 columns are migration
/// `0027`'s copytrade (B2) fields, `NULL` for a scanner-sourced proposal.
type PendingEntryRow = (
    i64,
    String,
    Option<i32>,
    Option<i32>,
    Option<f64>,
    f64,
    String,
    f64,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<bool>,
);

/// Approve-time slice of the `leader_trades` row linked to a confirm pending
/// (`pending_entry_id`). Enough to detect V4 and verify the carried route
/// plan. `plan_sim_*` columns are Plan-2 **warm shadow telemetry** only —
/// they must not authorize live fills (approve cold-re-sims instead).
#[derive(Debug, Clone)]
pub struct PendingCopyRouteContext {
    pub venue: Option<String>,
    pub route_plan_json: Option<serde_json::Value>,
    pub our_size_weth: Option<f64>,
    /// Plan-2 warm shadow — not a live gate fill.
    pub plan_sim_buy_ok: Option<bool>,
    /// Plan-2 warm shadow — not a live gate fill.
    pub plan_sim_sell_ok: Option<bool>,
    /// Plan-2 warm shadow — not a live gate fill.
    pub plan_sim_tokens_out: Option<String>,
    /// Plan-2 warm shadow — not a live gate fill.
    pub plan_sim_haircut_bps: Option<i32>,
}

#[derive(sqlx::FromRow)]
struct PendingCopyRouteRow {
    venue: Option<String>,
    route_plan_json: Option<serde_json::Value>,
    our_size_weth: Option<f64>,
    plan_sim_buy_ok: Option<bool>,
    plan_sim_sell_ok: Option<bool>,
    plan_sim_tokens_out: Option<String>,
    plan_sim_haircut_bps: Option<i32>,
}

// NUMERIC read-path gotcha: with the `bigdecimal` sqlx feature enabled, NUMERIC
// columns (`scores.top10_pct`, `outcomes.return_*`) decode to `BigDecimal` on
// READ. Future SELECTs that want `f64` must `CAST(... AS DOUBLE PRECISION)` in
// SQL or read into `BigDecimal` — decoding NUMERIC directly into f64 will fail.

#[derive(Clone)]
pub struct Store {
    pool: PgPool,
}

/// Read-side row shape for `positions` selects. A named `FromRow` struct
/// rather than a tuple because sqlx's tuple `FromRow` impls stop at 16
/// columns and this select is past that.
#[derive(sqlx::FromRow)]
struct PositionRow {
    id: i64,
    token_address: String,
    mode: String,
    state: String,
    entry_price_weth: f64,
    size_tokens: f64,
    size_weth_in: f64,
    weth_out: f64,
    peak_price_weth: Option<f64>,
    ladder_stage: i32,
    close_reason: Option<String>,
    opened_at_unix: i64,
    exit_policy: String,
    personal_tp_mult: Option<f64>,
    personal_tp_pct: Option<i32>,
    route_venue: String,
    max_hold_secs: Option<i32>,
    stop_loss_enabled: bool,
    fresh_capital_weth: f64,
    pool_id: Option<String>,
    route_plan_json: Option<serde_json::Value>,
}

impl From<PositionRow> for Position {
    fn from(r: PositionRow) -> Self {
        Position {
            id: r.id,
            token_address: r.token_address,
            mode: r.mode,
            state: r.state,
            entry_price_weth: r.entry_price_weth,
            size_tokens: r.size_tokens,
            size_weth_in: r.size_weth_in,
            weth_out: r.weth_out,
            peak_price_weth: r.peak_price_weth,
            ladder_stage: r.ladder_stage,
            close_reason: r.close_reason,
            opened_at_unix: r.opened_at_unix,
            exit_policy: r.exit_policy,
            personal_tp_mult: r.personal_tp_mult,
            personal_tp_pct: r.personal_tp_pct,
            route_venue: r.route_venue,
            max_hold_secs: r.max_hold_secs,
            stop_loss_enabled: r.stop_loss_enabled,
            fresh_capital_weth: r.fresh_capital_weth,
            pool_id: r.pool_id,
            route_plan_json: r.route_plan_json,
        }
    }
}

/// The shared `positions` column list for `PositionRow` selects — every
/// NUMERIC cast to `float8` per the module-top gotcha.
const POSITION_COLUMNS: &str = "id, token_address, mode, state,
     entry_price_weth::float8, size_tokens::float8, size_weth_in::float8,
     weth_out::float8, peak_price_weth::float8, ladder_stage, close_reason,
     EXTRACT(EPOCH FROM opened_at)::int8 AS opened_at_unix,
     exit_policy, personal_tp_mult::float8, personal_tp_pct::int, route_venue,
     max_hold_secs::int, stop_loss_enabled, fresh_capital_weth::float8, pool_id, route_plan_json";

/// Read-side row shape for a V4 paper position's view of `positions`
/// (`route_venue = 'v4'`) — mirrors [`V4PaperPosition`]. C0 (2026-07-26
/// plan, migration `0029`): V4 paper used to live in its own
/// `v4_paper_positions` table (migration `0024`); this now reads/writes the
/// shared `positions` table instead, filtered on `route_venue`.
#[derive(sqlx::FromRow)]
struct V4PaperPositionRow {
    id: i64,
    token_address: String,
    pool_id: String,
    leader: Option<String>,
    state: String,
    entry_price_weth: f64,
    size_tokens: f64,
    size_weth_in: f64,
    weth_out: f64,
    peak_price_weth: Option<f64>,
    ladder_stage: i32,
    close_reason: Option<String>,
    opened_at_unix: i64,
}

impl From<V4PaperPositionRow> for V4PaperPosition {
    fn from(r: V4PaperPositionRow) -> Self {
        V4PaperPosition {
            id: r.id,
            token_address: r.token_address,
            pool_id: r.pool_id,
            leader: r.leader,
            state: r.state,
            entry_price_weth: r.entry_price_weth,
            size_tokens: r.size_tokens,
            size_weth_in: r.size_weth_in,
            weth_out: r.weth_out,
            peak_price_weth: r.peak_price_weth,
            ladder_stage: r.ladder_stage,
            close_reason: r.close_reason,
            opened_at_unix: r.opened_at_unix,
        }
    }
}

/// `positions` column list for a V4 paper row select, aliased/cast to match
/// [`V4PaperPositionRow`]. `pool_id` and `entry_leader` (aliased `leader`)
/// are guaranteed non-NULL for every `route_venue = 'v4'` row —
/// `open_v4_paper_position` always sets both.
const V4_PAPER_POSITION_COLUMNS: &str = "id, token_address, pool_id, entry_leader AS leader, state,
     entry_price_weth::float8, size_tokens::float8, size_weth_in::float8,
     weth_out::float8, peak_price_weth::float8, ladder_stage, close_reason,
     EXTRACT(EPOCH FROM opened_at)::int8 AS opened_at_unix";

#[derive(sqlx::FromRow)]
struct LeaderTradeRow {
    id: i64,
    leader: String,
    leader_handle: Option<String>,
    token: String,
    side: String,
    actionable: bool,
    leader_price_weth: Option<f64>,
    leader_mc_weth: Option<f64>,
    leader_size_weth: Option<f64>,
    our_mark_price_weth: Option<f64>,
    our_revm_price_weth: Option<f64>,
    haircut_bps: Option<i32>,
    slippage_bps: Option<f64>,
    our_size_weth: Option<f64>,
    position_id: Option<i64>,
    position_state: Option<String>,
    latency_ms: Option<i64>,
    tx_hash: Option<String>,
    gate_reason: Option<String>,
    ws_arrival_ms: Option<i64>,
    ws_to_receipt_ms: Option<i64>,
    ws_to_classified_ms: Option<i64>,
    ws_to_decision_ms: Option<i64>,
    ws_to_sim_ms: Option<i64>,
    ws_to_position_ms: Option<i64>,
    ws_to_mark_ms: Option<i64>,
    /// A6 (2026-07-26 copytrade-paper-to-live plan): `None` for paper
    /// entries and pre-migration-`0025` rows. Set only for live entries
    /// (`copy_live_enter`), measuring ws-arrival to `execute_buy` returning
    /// (sign + broadcast + receipt wait) — the cost of going live, isolated
    /// from the sim time both paper and live share.
    ws_to_tx_sent_ms: Option<i64>,
    /// B2 (2026-07-26 plan, migration `0027`): set when this trade produced
    /// a confirm-mode proposal instead of (yet) a position — see
    /// `Store::set_leader_trade_pending`.
    pending_entry_id: Option<i64>,
    created_at_unix: i64,
    venue: Option<String>,
    resolve_source: Option<String>,
    route_confidence: Option<String>,
    token_symbol: Option<String>,
}

impl Store {
    pub async fn connect(url: &str) -> Result<Self> {
        // 15 (was 8): the outcome tracker now evaluates up to 5 tokens
        // concurrently, each upserting on its own connection. Keeping the pool
        // at 8 risked those upserts starving the hot-path `persist_and_broadcast`
        // writes; 15 leaves comfortable headroom for both.
        let pool = PgPoolOptions::new()
            .max_connections(15)
            .connect(url)
            .await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self { pool })
    }

    pub async fn insert_launch(&self, l: &TokenLaunch) -> Result<()> {
        sqlx::query(
            "INSERT INTO launches (token_address, pool_address, weth_is_token0, fee_tier, deployer, launch_block)
             VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT (token_address) DO NOTHING",
        )
        .bind(&l.token_address).bind(&l.pool_address).bind(l.weth_is_token0)
        .bind(l.fee_tier as i32).bind(&l.deployer).bind(l.launch_block as i64)
        .execute(&self.pool).await?;
        Ok(())
    }

    pub async fn insert_verdict(&self, v: &Verdict) -> Result<()> {
        sqlx::query(
            "INSERT INTO safety_verdicts (token_address, passed, reject_reason, haircut_bps, pool_supply_pct)
             VALUES ($1,$2,$3,$4,$5)",
        )
        .bind(&v.token_address).bind(v.passed).bind(&v.reject_reason)
        .bind(v.haircut_bps.map(|h| h as i64))
        .bind(v.pool_supply_pct.map(|p| p as i16))
        .execute(&self.pool).await?;
        Ok(())
    }

    pub async fn insert_score(&self, s: &Score) -> Result<()> {
        sqlx::query(
            "INSERT INTO scores (token_address, score, buyer_count, funding_sources, top10_pct, explanation,
                                  age_secs, buyers_per_min, buy_sell_ratio, liquidity_growing, funding_resolved,
                                  smart_wallets_in_first_10, pool_supply_pct_at_gate, haircut_bps)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)",
        )
        .bind(&s.token_address).bind(s.score).bind(s.buyer_count)
        .bind(s.funding_sources).bind(s.top10_pct).bind(&s.explanation)
        .bind(s.age_secs as i64).bind(s.buyers_per_min).bind(s.buy_sell_ratio)
        .bind(s.liquidity_growing).bind(s.funding_resolved)
        .bind(s.smart_wallets_in_first_10 as i32)
        .bind(s.pool_supply_pct_at_gate.map(|p| p as i16))
        .bind(s.haircut_bps.map(|h| h as i64))
        .execute(&self.pool).await?;
        Ok(())
    }

    /// Pin the launch-price baseline once, from the token's first observed
    /// post-gate swap (see `pipeline::run`'s doc comment for why the literal
    /// `PoolCreated` block is unusable: pools launch with 0 WETH here).
    /// Idempotent — the `WHERE ... IS NULL` guard means a duplicate call (a
    /// retried task, or the same launch racing itself) can't clobber an
    /// already-pinned value, mirroring the pin-once pattern already used for
    /// `safety_verdicts.pool_supply_pct`.
    pub async fn set_launch_price(&self, token_address: &str, price_weth: f64) -> Result<()> {
        sqlx::query(
            "UPDATE launches SET launch_price_weth = $2
             WHERE token_address = $1 AND launch_price_weth IS NULL",
        )
        .bind(token_address)
        .bind(price_weth)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record the token's total supply once, right after the gate passes (see
    /// `pipeline::run` / `chain::token_total_supply`). Unlike `launch_price_weth`
    /// this is a static ERC-20 property that never legitimately changes, but
    /// pinned with the same `WHERE ... IS NULL` idempotent guard anyway — cheap
    /// insurance against a retried task double-writing, and consistent with
    /// every other "capture once" column in this table. Feeds the entry-MC
    /// floor gate (`docs/EDGE-ANALYSIS.md` §13, migration `0013`).
    pub async fn set_total_supply(&self, token_address: &str, total_supply: f64) -> Result<()> {
        sqlx::query(
            "UPDATE launches SET total_supply = $2
             WHERE token_address = $1 AND total_supply IS NULL",
        )
        .bind(token_address)
        .bind(total_supply)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record the token's display symbol once, best-effort (migration `0021`) —
    /// see `chain::token_symbol`'s doc comment for why this is purely
    /// cosmetic and never blocks ingestion. Writes when the column is NULL
    /// *or* empty string (an earlier failed write used to leave `''` which
    /// then permanently blocked the `IS NULL` pin-once guard).
    pub async fn set_token_symbol(&self, token_address: &str, symbol: &str) -> Result<()> {
        sqlx::query(
            "UPDATE launches SET token_symbol = $2
             WHERE token_address = $1
               AND (token_symbol IS NULL OR btrim(token_symbol) = '')",
        )
        .bind(token_address)
        .bind(symbol)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Current persisted symbol for a launch, if any. Used to skip redundant
    /// RPC/GMGN lookups when the symbol is already filled.
    pub async fn get_token_symbol(&self, token_address: &str) -> Result<Option<String>> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT token_symbol FROM launches WHERE token_address = $1")
                .bind(token_address)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|(s,)| s).filter(|s| !s.trim().is_empty()))
    }

    /// Launches that have aged past the 5-minute horizon and still need a label:
    /// either no `outcomes` row yet, or a non-terminal (`survived`) row that is
    /// still inside the re-check window *and* hasn't been re-checked in the
    /// last 10 minutes. Terminal rows (`rugged`/`died`) and tokens that have
    /// settled past the window are excluded so we stop re-checking them.
    ///
    /// The re-check window is **25h, not 24h**: `outcomes::evaluate_token` now
    /// tries to freeze a real `return_24h` snapshot once a token's age passes
    /// the 24h mark (see its doc comment) — cutting the window off at exactly
    /// 24h would mean no due-tick ever has `age_secs >= 86400`, so `return_24h`
    /// could never actually be captured. The extra hour is a grace window,
    /// comfortably wider than the 10-minute re-check throttle, guaranteeing at
    /// least one qualifying tick past the 24h mark before the token ages out.
    ///
    /// Also now selects `launch_price_weth` (the pinned baseline — NULL if
    /// never captured), so `outcomes::evaluate_token` can compute a real
    /// `return_mult` instead of the historical hardcoded `0.0`. Per the
    /// module-top NUMERIC gotcha, cast to `float8` on the way out.
    ///
    /// Two other changes vs the original "return everything, sequentially"
    /// query (unchanged from the outcome-tracker backlog fix):
    ///
    /// * **Survived tokens are re-checked on a horizon schedule, not a blind
    ///   cadence.** Each `evaluate_token` runs a full revm honeypot sim (~100s
    ///   of `eth_getStorageAt`), so re-checking every 10 minutes for 25h meant
    ///   ~150 sims per surviving token. Since the analysis only consumes the
    ///   frozen 5m/1h/24h snapshots + final label, a survived token is now due
    ///   only as each horizon bucket comes up to freeze — keyed on `updated_at`
    ///   vs the horizon time so it fires ~once at 1h and once at 24h (≈3 sims
    ///   total) and stays correct even when the launch price was never pinned
    ///   (NULL `return_*`). Combined with the gate-passed filter this cut the
    ///   tracker's `eth_getStorageAt` volume by ~an order of magnitude
    ///   (docs: RPC-cost reduction 2026-07-14). The trade-off: the *intermediate*
    ///   label goes stale between horizons (a token that rugs at hour 3 keeps
    ///   its old label until the 24h check) — harmless, since nothing
    ///   operational reads this table and the final label is still correct.
    ///   New (unlabelled) tokens are unaffected and still picked up on the first
    ///   tick past 5 minutes; a transiently-failed eval retries on a short
    ///   throttle so its 5m snapshot isn't lost.
    /// * **The batch is bounded and split** so it can't grow unbounded and so
    ///   the oldest backlog still drains: `newest_limit` freshest-first
    ///   (`o.token_address IS NULL` sorts first so brand-new tokens win ties)
    ///   plus `oldest_limit` oldest-first as a reserve. `UNION` dedups the
    ///   overlap when the backlog is smaller than the two limits combined.
    ///
    /// Returns the selected candidates plus the *total* backlog size (rows
    /// matching the due predicate before the batch cap), so the tracker can log
    /// backlog growth rather than it being discoverable only by querying the DB.
    /// `age_secs` is `now() - detected_at` in seconds.
    /// `max_failures` is the poison-pill give-up threshold (migration `0008`):
    /// a token whose `outcomes.eval_failures` has reached it is dropped from the
    /// due set entirely so a few hang-on-eval contracts can't monopolize the
    /// bounded batch. Note the label predicate now also admits `label IS NULL`
    /// rows — a failed-but-not-given-up token has an `outcomes` row (written by
    /// `record_outcome_failure`) with a NULL label, and must still be retried.
    pub async fn launches_due_for_outcome(
        &self,
        newest_limit: i64,
        oldest_limit: i64,
        max_failures: i32,
    ) -> Result<(Vec<OutcomeCandidate>, i64)> {
        let rows = sqlx::query_as::<_, (String, String, bool, f64, Option<f64>, i64)>(
            "WITH due AS (
                 SELECT l.token_address, l.pool_address, l.weth_is_token0, l.detected_at,
                        l.launch_price_weth::float8 AS launch_price_weth,
                        (o.token_address IS NULL) AS unlabelled,
                        count(*) OVER () AS backlog
                 FROM launches l
                 LEFT JOIN outcomes o ON o.token_address = l.token_address
                 WHERE l.detected_at <= now() - interval '5 minutes'
                   AND COALESCE(o.eval_failures, 0) < $3
                   -- Only track tokens that PASSED the safety gate. The
                   -- score-vs-outcome analysis (what this table feeds) joins on
                   -- `scores`, which only exist for gate-passed tokens; the ~75%
                   -- the gate rejected were never scored and never tradable, so
                   -- re-simulating them every cycle burned RPC for data nothing
                   -- reads (docs: RPC-cost reduction 2026-07-14).
                   AND EXISTS (
                         SELECT 1 FROM safety_verdicts sv
                         WHERE sv.token_address = l.token_address AND sv.passed
                   )
                   AND (
                     -- Never evaluated: first tick past 5m captures the 5m
                     -- snapshot + the initial label.
                     o.token_address IS NULL
                     -- Prior eval failed (row exists, label still NULL): retry on
                     -- a short throttle so a transient RPC blip still lands a ~5m
                     -- snapshot; bounded by the poison-pill counter above.
                     OR (o.label IS NULL
                         AND (o.updated_at IS NULL OR o.updated_at < now() - interval '5 minutes'))
                     -- Already labelled + still alive: re-check ONLY when a
                     -- horizon bucket (1h, 24h) is due to freeze, not on a blind
                     -- 10-minute cadence. Keyed on `updated_at` vs the horizon
                     -- time so it fires ~once per horizon (≈3 sims/token total,
                     -- vs up to ~150) and stays correct even for an un-pinned
                     -- (NULL return_*) launch price.
                     OR (o.label NOT IN ('rugged','died')
                         AND l.detected_at > now() - interval '25 hours'
                         AND (
                              (now() - l.detected_at >= interval '1 hour'
                                 AND o.updated_at < l.detected_at + interval '1 hour')
                           OR (now() - l.detected_at >= interval '24 hours'
                                 AND o.updated_at < l.detected_at + interval '24 hours')
                         ))
                   )
             )
             (SELECT token_address, pool_address, weth_is_token0,
                     EXTRACT(EPOCH FROM (now() - detected_at))::float8 AS age_secs,
                     launch_price_weth, backlog
              FROM due
              ORDER BY unlabelled DESC, detected_at DESC
              LIMIT $1)
             UNION
             (SELECT token_address, pool_address, weth_is_token0,
                     EXTRACT(EPOCH FROM (now() - detected_at))::float8 AS age_secs,
                     launch_price_weth, backlog
              FROM due
              ORDER BY detected_at ASC
              LIMIT $2)",
        )
        .bind(newest_limit)
        .bind(oldest_limit)
        .bind(max_failures)
        .fetch_all(&self.pool)
        .await?;

        let backlog = rows.first().map(|r| r.5).unwrap_or(0);
        let candidates = rows
            .into_iter()
            .map(
                |(token_address, pool_address, weth_is_token0, age_secs, launch_price_weth, _)| {
                    OutcomeCandidate {
                        token_address,
                        pool_address,
                        weth_is_token0,
                        age_secs,
                        launch_price_weth,
                    }
                },
            )
            .collect();
        Ok((candidates, backlog))
    }

    /// Upsert a token's outcome. Mirrors the other inserts. The `return_*`
    /// columns are NUMERIC; we bind `Option<f64>` (FLOAT8) and let Postgres
    /// apply its float8→numeric assignment cast on write — the same pattern
    /// `insert_score` uses for `scores.top10_pct`. (Per the module-top gotcha,
    /// the NUMERIC concern is on the READ path: a future SELECT of `return_*`
    /// must CAST to double precision or read into `BigDecimal`.)
    ///
    /// `return_5m`/`return_1h`/`return_24h` **freeze on first non-null write**
    /// (`COALESCE(outcomes.x, EXCLUDED.x)` keeps the existing value if one is
    /// already there) — each column is meant to be a snapshot *at* that
    /// horizon, not a continuously-drifting "latest reading," so once
    /// `outcomes::evaluate_token` has written a bucket, later ticks must not
    /// overwrite it. `label` is NOT frozen this way — it always takes the
    /// latest value, since a token's current state (rugged/died/survived) is
    /// exactly what should keep updating.
    pub async fn upsert_outcome(&self, o: &Outcome) -> Result<()> {
        sqlx::query(
            "INSERT INTO outcomes (token_address, label, return_5m, return_1h, return_24h)
             VALUES ($1,$2,$3,$4,$5)
             ON CONFLICT (token_address) DO UPDATE SET
                label      = EXCLUDED.label,
                return_5m  = COALESCE(outcomes.return_5m, EXCLUDED.return_5m),
                return_1h  = COALESCE(outcomes.return_1h, EXCLUDED.return_1h),
                return_24h = COALESCE(outcomes.return_24h, EXCLUDED.return_24h),
                eval_failures = 0,
                updated_at = now()",
        )
        .bind(&o.token_address)
        .bind(&o.label)
        .bind(o.return_5m)
        .bind(o.return_1h)
        .bind(o.return_24h)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record one *consecutive* eval failure (timeout or transient error) for a
    /// token and return its new running count. Creates the `outcomes` row if the
    /// token has never been evaluated (label stays NULL — the eval never
    /// produced a label), and stamps `updated_at` so the tracker's 10-minute
    /// re-check throttle applies immediately — a poison pill therefore stops
    /// being retried every tick the moment it first fails, instead of only once
    /// it crosses the give-up threshold. A later successful `upsert_outcome`
    /// resets this to 0. Once it reaches the tracker's `max_failures`,
    /// `launches_due_for_outcome` drops the token entirely. See migration `0008`.
    pub async fn record_outcome_failure(&self, token_address: &str) -> Result<i32> {
        let row: (i32,) = sqlx::query_as(
            "INSERT INTO outcomes (token_address, eval_failures)
             VALUES ($1, 1)
             ON CONFLICT (token_address) DO UPDATE SET
                eval_failures = outcomes.eval_failures + 1,
                updated_at = now()
             RETURNING eval_failures",
        )
        .bind(token_address)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }

    // ---- Confirm mode (Milestone 4, Task 4.4) ------------------------------

    /// Park a qualifying entry signal for a human decision instead of
    /// auto-entering (confirm mode). `size_weth` is informational only — see
    /// migration `0009`'s doc comment.
    pub async fn insert_pending_entry(
        &self,
        token_address: &str,
        score: Option<i32>,
        funding_sources: Option<i32>,
        mc_weth: Option<f64>,
        size_weth: f64,
    ) -> Result<i64> {
        let row: (i64,) = sqlx::query_as(
            "INSERT INTO pending_entries (token_address, score, funding_sources, mc_weth, size_weth)
             VALUES ($1,$2,$3,$4,$5)
             RETURNING id",
        )
        .bind(token_address)
        .bind(score)
        .bind(funding_sources)
        .bind(mc_weth)
        .bind(size_weth)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }

    fn pending_entry_from_row(row: PendingEntryRow) -> PendingEntry {
        PendingEntry {
            id: row.0,
            token_address: row.1,
            score: row.2,
            funding_sources: row.3,
            mc_weth: row.4,
            size_weth: row.5,
            status: row.6,
            created_at_unix: row.7 as i64,
            position_id: row.8,
            leader: row.9,
            pool_address: row.10,
            weth_is_token0: row.11,
        }
    }

    /// B2 (2026-07-26 plan, migration `0027`): a copytrade-sourced proposal
    /// — same `pending_entries` row shape as [`Self::insert_pending_entry`],
    /// with `leader`/`pool_address`/`weth_is_token0` set so
    /// `server::approve_entry` can call `execution::copy_live_enter` at
    /// approval time. `score`/`funding_sources` don't apply to copytrade
    /// (that's a scanner-checkpoint signal) and are always `NULL` here.
    ///
    /// Upserts a placeholder `launches` row first: `pending_entries.token_address`
    /// FK-requires `launches`, but V4 (and some V3) copy tokens never pass
    /// through the scanner. Same pattern as [`Self::open_v4_copytrade_position`].
    pub async fn insert_pending_copy_entry(
        &self,
        token_address: &str,
        leader: &str,
        pool_address: &str,
        weth_is_token0: bool,
        mc_weth: Option<f64>,
        size_weth: f64,
    ) -> Result<i64> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO launches (token_address, pool_address, weth_is_token0, fee_tier, launch_block)
             VALUES ($1, $2, $3, 0, 0)
             ON CONFLICT (token_address) DO NOTHING",
        )
        .bind(token_address)
        .bind(pool_address)
        .bind(weth_is_token0)
        .execute(&mut *tx)
        .await?;
        let row: (i64,) = sqlx::query_as(
            "INSERT INTO pending_entries (token_address, mc_weth, size_weth, leader, pool_address, weth_is_token0)
             VALUES ($1,$2,$3,$4,$5,$6)
             RETURNING id",
        )
        .bind(token_address)
        .bind(mc_weth)
        .bind(size_weth)
        .bind(leader)
        .bind(pool_address)
        .bind(weth_is_token0)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row.0)
    }

    pub async fn get_pending_entry(&self, id: i64) -> Result<Option<PendingEntry>> {
        let row = sqlx::query_as::<_, PendingEntryRow>(
            "SELECT id, token_address, score, funding_sources, mc_weth::float8, size_weth::float8, status,
                    EXTRACT(EPOCH FROM created_at)::float8, position_id, leader, pool_address, weth_is_token0
             FROM pending_entries WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Self::pending_entry_from_row))
    }

    /// Every currently-undecided proposal, oldest first (for a `/control/pending`
    /// listing).
    pub async fn list_pending_entries(&self) -> Result<Vec<PendingEntry>> {
        let rows = sqlx::query_as::<_, PendingEntryRow>(
            "SELECT id, token_address, score, funding_sources, mc_weth::float8, size_weth::float8, status,
                    EXTRACT(EPOCH FROM created_at)::float8, position_id, leader, pool_address, weth_is_token0
             FROM pending_entries WHERE status = 'pending' ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Self::pending_entry_from_row).collect())
    }

    /// Atomically transition a pending entry to `approved`/`rejected`, guarded
    /// by `WHERE status = 'pending'` so a double-tap (or an approve/reject
    /// race from two taps) can only ever land once. Returns `None` when the
    /// row was already decided (or doesn't exist) — the caller treats that as
    /// "nothing to do", not an error.
    ///
    /// Callers (see `server::approve_entry`) MUST run staleness/exposure/
    /// already-open checks *before* calling this with `approve: true` — this
    /// claim is terminal, so anything that turns out to be a reason not to
    /// enter after the claim (a `paper_enter` failure) leaves the row stuck
    /// `approved` with no position (see `set_pending_entry_position`'s doc
    /// comment). Pre-checking narrows that stuck state to genuinely rare
    /// failures instead of the common "approved after going stale" case.
    pub async fn decide_pending_entry(
        &self,
        id: i64,
        approve: bool,
    ) -> Result<Option<PendingEntry>> {
        let status = if approve { "approved" } else { "rejected" };
        let row = sqlx::query_as::<_, PendingEntryRow>(
            "UPDATE pending_entries SET status = $2, decided_at = now()
             WHERE id = $1 AND status = 'pending'
             RETURNING id, token_address, score, funding_sources, mc_weth::float8, size_weth::float8, status,
                       EXTRACT(EPOCH FROM created_at)::float8, position_id, leader, pool_address, weth_is_token0",
        )
        .bind(id)
        .bind(status)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Self::pending_entry_from_row))
    }

    /// Record the position an approved proposal actually resulted in.
    /// Best-effort bookkeeping, called after `paper_enter` succeeds — a
    /// failure here doesn't matter to trading correctness (the position
    /// itself is already durable), only to this audit trail. A row that's
    /// `status = 'approved'` with `position_id` still `NULL` means the claim
    /// landed but `paper_enter` then failed (rare: transient sim/store
    /// error) — visible for manual follow-up, not silently lost.
    pub async fn set_pending_entry_position(&self, id: i64, position_id: i64) -> Result<()> {
        sqlx::query("UPDATE pending_entries SET position_id = $2 WHERE id = $1")
            .bind(id)
            .bind(position_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // ---- Execution phase (Milestone 0) -------------------------------------

    /// Open a new position and return its generated id. `peak_price_weth` is
    /// seeded to the entry price (the initial high-water mark for the trailing
    /// stop); `state='open'`, `ladder_stage=0`, `weth_out=0`. WETH fields are
    /// ether-denominated `f64` per the `Position` unit convention. Binding
    /// `f64` into NUMERIC columns relies on Postgres' float8→numeric assignment
    /// cast, same as `insert_score`/`upsert_outcome`.
    /// `entry_score` / `entry_funding_sources` capture the entry signal (M4,
    /// migration `0007`) — the checkpoint score and resolved distinct funding
    /// sources at decision time. Both are `None` for manual entries and the
    /// pre-M4 path (no signal was evaluated). `entry_funding_sources` in
    /// particular can't be reconstructed later (see the migration), so the
    /// automated entry path must pass it here. `entry_mc_weth` (migration
    /// `0013`, `docs/EDGE-ANALYSIS.md` §13) is the same idea for market cap —
    /// §13 had to reconstruct it after the fact via a `total_supply` backfill;
    /// capturing it here means future validation of that finding won't need
    /// to repeat that dance.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_position(
        &self,
        token_address: &str,
        mode: &str,
        entry_price_weth: f64,
        size_tokens: f64,
        size_weth_in: f64,
        entry_score: Option<i32>,
        entry_funding_sources: Option<i32>,
        entry_mc_weth: Option<f64>,
    ) -> Result<i64> {
        let row: (i64,) = sqlx::query_as(
            "INSERT INTO positions
                 (token_address, mode, state, entry_price_weth, size_tokens, size_weth_in, peak_price_weth,
                  entry_score, entry_funding_sources, entry_mc_weth, fresh_capital_weth)
             VALUES ($1,$2,'open',$3,$4,$5,$3,$6,$7,$8,$5)
             RETURNING id",
        )
        .bind(token_address)
        .bind(mode)
        .bind(entry_price_weth)
        .bind(size_tokens)
        .bind(size_weth_in)
        .bind(entry_score)
        .bind(entry_funding_sources)
        .bind(entry_mc_weth)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }

    /// Atomically claim the sole open copytrade position for one
    /// `(token_address, entry_leader)` pair and create it. PostgreSQL advisory
    /// locking serializes contenders across watcher tasks/processes without
    /// imposing a uniqueness constraint on historical or manually-created
    /// positions. `Ok(None)` means another copy was already open.
    /// `exit_policy`/`personal_tp_mult`/`personal_tp_pct`/`max_hold_secs`/
    /// `stop_loss_enabled` are the leader config's exit policy, snapshotted
    /// onto the position row at open time — see migration `0016`/`0036`.
    /// `mode` is `"paper"` or `"live"` (B1, 2026-07-26 copytrade-paper-to-live
    /// plan) — previously hardcoded to `'paper'`, since copytrade had no live
    /// entry path.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_copytrade_position(
        &self,
        token_address: &str,
        entry_leader: &str,
        entry_price_weth: f64,
        size_tokens: f64,
        size_weth_in: f64,
        entry_mc_weth: Option<f64>,
        exit_policy: &str,
        personal_tp_mult: Option<f64>,
        personal_tp_pct: Option<i32>,
        route_venue: &str,
        max_hold_secs: Option<i32>,
        stop_loss_enabled: bool,
        mode: &str,
        cluster_peer_wallet: Option<&str>,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), hashtext($2))")
            .bind(token_address)
            .bind(entry_leader)
            .execute(&mut *tx)
            .await?;
        let (exists,): (bool,) = sqlx::query_as(
            "SELECT EXISTS(
                 SELECT 1 FROM positions
                 WHERE token_address = $1 AND entry_leader = $2 AND state <> 'closed'
             )",
        )
        .bind(token_address)
        .bind(entry_leader)
        .fetch_one(&mut *tx)
        .await?;
        if exists {
            tx.commit().await?;
            return Ok(None);
        }
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO positions
                 (token_address, mode, state, entry_price_weth, size_tokens, size_weth_in,
                  peak_price_weth, entry_mc_weth, entry_leader, exit_policy,
                  personal_tp_mult, personal_tp_pct, route_venue, max_hold_secs,
                  stop_loss_enabled, fresh_capital_weth, cluster_peer_wallet)
             VALUES ($1, $13, 'open', $3, $4, $5, $3, $6, $2, $7, $8, $9, $10, $11, $12, $5, $14)
             RETURNING id",
        )
        .bind(token_address)
        .bind(entry_leader)
        .bind(entry_price_weth)
        .bind(size_tokens)
        .bind(size_weth_in)
        .bind(entry_mc_weth)
        .bind(exit_policy)
        .bind(personal_tp_mult)
        .bind(personal_tp_pct)
        .bind(route_venue)
        .bind(max_hold_secs)
        .bind(stop_loss_enabled)
        .bind(mode)
        .bind(cluster_peer_wallet)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(id))
    }

    /// Atomically claim the sole open copytrade position for one
    /// `(token_address, entry_leader)` pair and open it as a **live V4**
    /// row carrying a verified [`RoutePlanRecord`]. Same advisory-lock
    /// dedup as [`Store::open_copytrade_position`]. Serializes `route_plan`
    /// before insert and errors if serialization fails. Synthesizes a
    /// placeholder `launches` row when needed (V4 has no pair address) —
    /// same FK pattern as [`Store::open_v4_paper_position`].
    #[allow(clippy::too_many_arguments)]
    pub async fn open_v4_copytrade_position(
        &self,
        token: &str,
        leader: &str,
        fill: &Fill,
        entry_mc_weth: Option<f64>,
        exit_policy: &str,
        personal_tp_mult: Option<f64>,
        personal_tp_pct: Option<i32>,
        max_hold_secs: Option<i32>,
        stop_loss_enabled: bool,
        route_plan: &RoutePlanRecord,
        cluster_peer_wallet: Option<&str>,
    ) -> Result<Option<i64>> {
        let route_plan_json = serde_json::to_value(route_plan)
            .map_err(|e| anyhow::anyhow!("serialize RoutePlanRecord: {e}"))?;
        let pool_id = route_plan
            .plan
            .hops()
            .iter()
            .find_map(|h| h.pool_id.map(|id| format!("{id:#x}")))
            .ok_or_else(|| anyhow::anyhow!("V4 route plan has no pool_id hop"))?;

        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), hashtext($2))")
            .bind(token)
            .bind(leader)
            .execute(&mut *tx)
            .await?;
        let (exists,): (bool,) = sqlx::query_as(
            "SELECT EXISTS(
                 SELECT 1 FROM positions
                 WHERE token_address = $1 AND entry_leader = $2 AND state <> 'closed'
             )",
        )
        .bind(token)
        .bind(leader)
        .fetch_one(&mut *tx)
        .await?;
        if exists {
            tx.commit().await?;
            return Ok(None);
        }
        sqlx::query(
            "INSERT INTO launches (token_address, pool_address, weth_is_token0, fee_tier, launch_block)
             VALUES ($1, $2, true, 0, 0)
             ON CONFLICT (token_address) DO NOTHING",
        )
        .bind(token)
        .bind(format!("v4:{pool_id}"))
        .execute(&mut *tx)
        .await?;
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO positions
                 (token_address, mode, state, entry_price_weth, size_tokens, size_weth_in,
                  peak_price_weth, entry_mc_weth, entry_leader, exit_policy,
                  personal_tp_mult, personal_tp_pct, route_venue, max_hold_secs,
                  stop_loss_enabled, fresh_capital_weth, pool_id, route_plan_json,
                  cluster_peer_wallet)
             VALUES ($1, 'live', 'open', $3, $4, $5, $3, $6, $2, $7, $8, $9, 'v4', $10,
                     $11, $5, $12, $13, $14)
             RETURNING id",
        )
        .bind(token)
        .bind(leader)
        .bind(fill.price_weth_per_token)
        .bind(fill.tokens)
        .bind(fill.weth)
        .bind(entry_mc_weth)
        .bind(exit_policy)
        .bind(personal_tp_mult)
        .bind(personal_tp_pct)
        .bind(max_hold_secs)
        .bind(stop_loss_enabled)
        .bind(&pool_id)
        .bind(&route_plan_json)
        .bind(cluster_peer_wallet)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(id))
    }

    /// Net realized PnL (WETH) from positions that *closed* within the last
    /// `window_secs`. Feeds the M4 daily-loss circuit breaker (Task 4.3).
    /// Realized only: open positions' unrealized marks are deliberately excluded
    /// so the breaker reacts to booked losses, not paper swings. Per the module
    /// NUMERIC gotcha the sum is cast to `float8`.
    pub async fn realized_pnl_since(&self, window_secs: i64) -> Result<f64> {
        let row: (f64,) = sqlx::query_as(
            "SELECT COALESCE(SUM(weth_out - size_weth_in), 0)::float8
             FROM positions
             WHERE state = 'closed'
               AND closed_at > now() - make_interval(secs => $1)",
        )
        .bind(window_secs as f64)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }

    /// Record an order attempt (buy/sell, paper/live) and return its id. Called
    /// synchronously before the fill it describes is treated as done.
    pub async fn record_order(&self, o: &NewOrder) -> Result<i64> {
        let row: (i64,) = sqlx::query_as(
            "INSERT INTO orders
                 (position_id, side, mode, tx_hash, status, weth_amount, token_amount,
                  fill_price_weth, slippage_bps_used, error, gas_weth)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
             RETURNING id",
        )
        .bind(o.position_id)
        .bind(&o.side)
        .bind(&o.mode)
        .bind(&o.tx_hash)
        .bind(&o.status)
        .bind(o.weth_amount)
        .bind(o.token_amount)
        .bind(o.fill_price_weth)
        .bind(o.slippage_bps_used)
        .bind(&o.error)
        .bind(o.gas_weth)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }

    /// Apply a full position state transition (persisted synchronously — spec
    /// §9). `closed_at` is stamped here the moment `state` becomes `'closed'`,
    /// and only once (`CASE ... closed_at` preserves an existing timestamp so a
    /// retried write can't move it).
    pub async fn update_position_state(&self, u: &PositionUpdate) -> Result<()> {
        sqlx::query(
            "UPDATE positions SET
                 state = $2,
                 size_tokens = $3,
                 weth_out = $4,
                 peak_price_weth = $5,
                 ladder_stage = $6,
                 close_reason = $7,
                 closed_at = CASE WHEN $2 = 'closed' THEN COALESCE(closed_at, now()) ELSE closed_at END
             WHERE id = $1",
        )
        .bind(u.id)
        .bind(&u.state)
        .bind(u.size_tokens)
        .bind(u.weth_out)
        .bind(u.peak_price_weth)
        .bind(u.ladder_stage)
        .bind(&u.close_reason)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Apply a confirmation-add fill (M4 Task 4.2): atomically increase both
    /// `size_tokens` and `size_weth_in` (cost basis) by the add's fill
    /// amounts. Deliberately does NOT touch `entry_price_weth` — the exit
    /// engine's TP/stop-loss multiples stay anchored to the original scout
    /// entry, not a blended average (a scale-in raises size, not the
    /// reference price). The caller (the position's own manager task, the
    /// sole owner of a position's mutable lifecycle — see `manager.rs`) must
    /// apply the same delta to its in-memory copy so a later
    /// `update_position_state` write doesn't stomp this with stale totals.
    ///
    /// `fresh` (B4, 2026-07-26 plan, migration `0028`) additionally adds
    /// `extra_weth_in` to `fresh_capital_weth` when true — a leader-follow
    /// scale-in (`ManagerCommand::ConfirmAdd`, scanner or copytrade) IS new
    /// capital at risk. `false` for a TP1-continuation add: it is self-funded
    /// from realized profit (`Config::tp1_add_reinvest_pct`'s doc comment),
    /// so it must not count toward the fresh-capital cap that scale-ins are
    /// checked against.
    pub async fn add_to_position(
        &self,
        id: i64,
        extra_tokens: f64,
        extra_weth_in: f64,
        fresh: bool,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE positions SET
                 size_tokens = size_tokens + $2,
                 size_weth_in = size_weth_in + $3,
                 fresh_capital_weth = fresh_capital_weth + CASE WHEN $4 THEN $3 ELSE 0 END
             WHERE id = $1",
        )
        .bind(id)
        .bind(extra_tokens)
        .bind(extra_weth_in)
        .bind(fresh)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Fetch a single position by id, regardless of state — used by the
    /// admin force-close endpoint to check a position's current state (and
    /// token address, to reach its manager via the registry) before acting
    /// on it. `None` if no such id exists.
    pub async fn get_position(&self, id: i64) -> Result<Option<Position>> {
        let row: Option<PositionRow> = sqlx::query_as(&format!(
            "SELECT {POSITION_COLUMNS} FROM positions WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Position::from))
    }

    /// All non-terminal positions, for boot recovery (respawn a watcher per
    /// row). Per the module-top NUMERIC gotcha, every NUMERIC column is cast to
    /// `float8` on the way out.
    pub async fn open_positions(&self) -> Result<Vec<Position>> {
        let rows: Vec<PositionRow> = sqlx::query_as(&format!(
            "SELECT {POSITION_COLUMNS}
             FROM positions
             WHERE state <> 'closed'
             ORDER BY id"
        ))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Position::from).collect())
    }

    /// Atomically claim + open a V4 paper position. Stored as a `positions`
    /// row with `route_venue = 'v4'` (C0, 2026-07-26 plan, migration
    /// `0029` — this used to insert into its own `v4_paper_positions`
    /// table, migration `0024`; that table is retired, folded into the one
    /// shared table so exposure/PnL accounting counts this capital by
    /// default). Same same-`(token, leader)` advisory-lock dedup discipline
    /// as `open_copytrade_position` — see that method's doc comment.
    /// `leader` is optional (a `None` caller — none exist yet, but the
    /// column allows it for a future non-copytrade V4 entry path).
    /// `Ok(None)` means a paper position for this `(token, leader)` pair is
    /// already open.
    ///
    /// `positions.token_address` has a FK to `launches(token_address)`, but
    /// a V4 pool has no `pool_address`/`weth_is_token0` to populate a real
    /// launch row with (singleton `PoolManager`, not a pair contract) — so
    /// this synthesizes a minimal placeholder launch, same pattern
    /// `copytrade::resolve::route_to_launch` uses for V3's `fee_tier`/
    /// `launch_block` fallbacks (`fee_tier = 0`, `launch_block = 0`,
    /// `deployer = NULL`), scoped inside the same advisory-locked
    /// transaction so no writer can race the synthesis with a partial
    /// insert failing the FK.
    pub async fn open_v4_paper_position(
        &self,
        token_address: &str,
        pool_id: &str,
        leader: Option<&str>,
        entry_price_weth: f64,
        size_tokens: f64,
        size_weth_in: f64,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;
        // `hashtext(NULL)` is NULL, not a stable value — advisory-lock on a
        // sentinel string instead so a `None` leader still serializes against
        // itself the same way a real leader address does.
        let lock_key = leader.unwrap_or("__no_leader__");
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), hashtext($2))")
            .bind(token_address)
            .bind(lock_key)
            .execute(&mut *tx)
            .await?;
        let (exists,): (bool,) = sqlx::query_as(
            "SELECT EXISTS(
                 SELECT 1 FROM positions
                 WHERE token_address = $1 AND route_venue = 'v4' AND state <> 'closed'
                   AND entry_leader IS NOT DISTINCT FROM $2
             )",
        )
        .bind(token_address)
        .bind(leader)
        .fetch_one(&mut *tx)
        .await?;
        if exists {
            tx.commit().await?;
            return Ok(None);
        }
        sqlx::query(
            "INSERT INTO launches (token_address, pool_address, weth_is_token0, fee_tier, launch_block)
             VALUES ($1, $2, true, 0, 0)
             ON CONFLICT (token_address) DO NOTHING",
        )
        .bind(token_address)
        .bind(format!("v4:{pool_id}"))
        .execute(&mut *tx)
        .await?;
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO positions
                 (token_address, mode, state, entry_price_weth, size_tokens, size_weth_in,
                  peak_price_weth, entry_leader, exit_policy, route_venue, fresh_capital_weth,
                  pool_id)
             VALUES ($1, 'paper', 'open', $3, $4, $5, $3, $2, 'ladder', 'v4', $5, $6)
             RETURNING id",
        )
        .bind(token_address)
        .bind(leader)
        .bind(entry_price_weth)
        .bind(size_tokens)
        .bind(size_weth_in)
        .bind(pool_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(id))
    }

    /// All non-terminal V4 paper positions, for boot recovery — mirrors
    /// `open_positions`, filtered to `route_venue = 'v4'`.
    pub async fn open_v4_paper_positions(&self) -> Result<Vec<V4PaperPosition>> {
        let rows: Vec<V4PaperPositionRow> = sqlx::query_as(&format!(
            "SELECT {V4_PAPER_POSITION_COLUMNS}
             FROM positions
             WHERE route_venue = 'v4' AND state <> 'closed'
             ORDER BY id"
        ))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(V4PaperPosition::from).collect())
    }

    /// Fetch a single launch by token address (for the position manager, which
    /// needs the pool address + WETH ordering that aren't on the `positions`
    /// row). `None` if the launch isn't recorded.
    pub async fn get_launch(&self, token_address: &str) -> Result<Option<TokenLaunch>> {
        let row = sqlx::query_as::<_, (String, String, bool, i32, Option<String>, i64)>(
            "SELECT token_address, pool_address, weth_is_token0, fee_tier, deployer, launch_block
             FROM launches WHERE token_address = $1",
        )
        .bind(token_address)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(token_address, pool_address, weth_is_token0, fee_tier, deployer, launch_block)| {
                TokenLaunch {
                    token_address,
                    pool_address,
                    weth_is_token0,
                    fee_tier: fee_tier as u32,
                    deployer,
                    launch_block: launch_block as u64,
                }
            },
        ))
    }

    /// Durably persist a resolved (or observed-but-unsupported) route for
    /// `token` on `venue` — the venue-agnostic sibling of `insert_launch`
    /// (migration `0018`). Idempotent: a later resolution for the same
    /// `(token, venue)` pair overwrites the row (routes can be re-verified
    /// with higher confidence, e.g. `receipt` -> `registry` on a repeat
    /// sighting), never duplicates it.
    pub async fn upsert_venue_registry(
        &self,
        token_address: &str,
        route: &crate::venues::RouteDescriptor,
    ) -> Result<()> {
        let route_json = serde_json::to_value(route)?;
        sqlx::query(
            "INSERT INTO venue_registry
                 (token_address, venue, pool_address, pool_id, weth_is_token0, fee_tier,
                  resolve_source, confidence, route_json, updated_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9, now())
             ON CONFLICT (token_address, venue) DO UPDATE SET
                 pool_address = EXCLUDED.pool_address,
                 pool_id = EXCLUDED.pool_id,
                 weth_is_token0 = EXCLUDED.weth_is_token0,
                 fee_tier = EXCLUDED.fee_tier,
                 resolve_source = EXCLUDED.resolve_source,
                 confidence = EXCLUDED.confidence,
                 route_json = EXCLUDED.route_json,
                 updated_at = now()",
        )
        .bind(token_address)
        .bind(route.venue.as_str())
        .bind(&route.pool_address)
        .bind(&route.pool_id)
        .bind(route.weth_is_token0)
        .bind(route.fee_tier.map(|f| f as i32))
        .bind(route.resolve_source.as_str())
        .bind(route.confidence.as_str())
        .bind(route_json)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Drop a persisted route that has been proven wrong (not merely
    /// incomplete), so the resolver re-derives it from a receipt instead of
    /// replaying it forever. Needed because the resolver's warm tiers return
    /// before receipt extraction runs: without a way to delete, a bad row is
    /// permanent. Today's only caller is the `docs/BUGS.md` #10 check for a V4
    /// route naming a pool that doesn't trade its own token.
    pub async fn delete_venue_registry(&self, token_address: &str, venue: &str) -> Result<()> {
        sqlx::query("DELETE FROM venue_registry WHERE token_address = $1 AND venue = $2")
            .bind(token_address)
            .bind(venue)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Warm-registry lookup — the second resolver tier after the in-process
    /// cache (see `venues::RouteCache` / `resolve::resolve_route`). `None`
    /// if this token has never been route-resolved before.
    pub async fn get_venue_registry(
        &self,
        token_address: &str,
    ) -> Result<Option<crate::venues::RouteDescriptor>> {
        let row: Option<(serde_json::Value,)> = sqlx::query_as(
            "SELECT route_json FROM venue_registry WHERE token_address = $1
             ORDER BY updated_at DESC LIMIT 1",
        )
        .bind(token_address)
        .fetch_optional(&self.pool)
        .await?;
        Ok(match row {
            Some((json,)) => Some(serde_json::from_value(json)?),
            None => None,
        })
    }

    /// Persist a resolved-and-verified `PoolKey`, keyed by `pool_id` — the
    /// durable identity V4 addresses pools by, independent of any one
    /// token (2026-07-26 plan §4.1/Phase 1). Callers must have already run
    /// `PoolKey::verify` before calling this; the store trusts it verbatim.
    pub async fn upsert_v4_pool(
        &self,
        pool_id: &str,
        key: &crate::venues::PoolKey,
        block_number: u64,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO v4_pools (pool_id, currency0, currency1, fee, tick_spacing, hooks, block_number)
             VALUES ($1,$2,$3,$4,$5,$6,$7)
             ON CONFLICT (pool_id) DO NOTHING",
        )
        .bind(pool_id)
        .bind(&key.currency0)
        .bind(&key.currency1)
        .bind(key.fee as i32)
        .bind(key.tick_spacing)
        .bind(&key.hooks)
        .bind(block_number as i64)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Warm lookup for a previously-resolved `PoolKey` by `pool_id` — read
    /// before falling back to an `Initialize` log RPC (plan §4.1 tier 3).
    pub async fn get_v4_pool(&self, pool_id: &str) -> Result<Option<crate::venues::PoolKey>> {
        let row: Option<(String, String, i32, i32, String)> = sqlx::query_as(
            "SELECT currency0, currency1, fee, tick_spacing, hooks FROM v4_pools WHERE pool_id = $1",
        )
        .bind(pool_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(currency0, currency1, fee, tick_spacing, hooks)| crate::venues::PoolKey {
                currency0,
                currency1,
                fee: fee as u32,
                tick_spacing,
                hooks,
            },
        ))
    }

    /// Last block the supervised venue indexer (`venues::indexer`) fully
    /// processed for `venue` — `None` means it has never run (first boot),
    /// which the caller treats as "start from latest" rather than a full
    /// historical backfill.
    pub async fn get_indexer_cursor(&self, venue: &str) -> Result<Option<i64>> {
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT last_block FROM venue_indexer_cursor WHERE venue = $1")
                .bind(venue)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(b,)| b))
    }

    /// Persist the indexer's progress after each processed block/chunk so a
    /// restart resumes with a bounded `eth_getLogs` backfill instead of
    /// either missing the gap or re-scanning from genesis.
    pub async fn set_indexer_cursor(&self, venue: &str, last_block: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO venue_indexer_cursor (venue, last_block, updated_at)
             VALUES ($1, $2, now())
             ON CONFLICT (venue) DO UPDATE SET last_block = EXCLUDED.last_block, updated_at = now()",
        )
        .bind(venue)
        .bind(last_block)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Read the single-row control state, creating it with defaults if the row
    /// is somehow absent (migration seeds it, but this is defensive). Returns
    /// `(mode, killed, copy_allow_v4, copy_allow_v2, float_rebalance_enabled,
    /// copy_solo_enabled, copy_cluster_enabled, copy_fast_path, risk_limits,
    /// cluster_params)`.
    /// The risk-limit fields (migration `0026`, A7) are `None` per-field until
    /// an operator edits them from the dashboard — `Config` is the fallback
    /// for any `None`. Cluster params (migration `0043`) are NOT NULL with
    /// research-baseline defaults.
    pub async fn load_control(
        &self,
    ) -> Result<(
        String,
        bool,
        bool,
        bool,
        bool,
        bool,
        bool,
        bool,
        RiskLimitsOverride,
        ClusterParams,
    )> {
        #[derive(sqlx::FromRow)]
        struct ControlRow {
            mode: String,
            killed: bool,
            copy_allow_v4: bool,
            copy_allow_v2: bool,
            float_rebalance_enabled: bool,
            copy_solo_enabled: bool,
            copy_cluster_enabled: bool,
            copy_fast_path: bool,
            max_concurrent_positions: Option<i32>,
            max_total_at_risk_weth: Option<f64>,
            per_token_max_weth: Option<f64>,
            daily_loss_breaker_weth: Option<f64>,
            cluster_scout_weth: f64,
            cluster_confirm_weth: f64,
            cluster_window_secs: i32,
            cluster_neo_min_buy_weth: f64,
            cluster_tp_mult: f64,
            cluster_tp_pct: i32,
            cluster_max_hold_secs: i32,
        }
        sqlx::query("INSERT INTO control (id) VALUES (true) ON CONFLICT (id) DO NOTHING")
            .execute(&self.pool)
            .await?;
        let row: ControlRow = sqlx::query_as(
            "SELECT mode, killed, copy_allow_v4, copy_allow_v2, float_rebalance_enabled,
                    copy_solo_enabled, copy_cluster_enabled, copy_fast_path,
                    max_concurrent_positions, max_total_at_risk_weth, per_token_max_weth,
                    daily_loss_breaker_weth,
                    cluster_scout_weth, cluster_confirm_weth, cluster_window_secs,
                    cluster_neo_min_buy_weth,
                    cluster_tp_mult, cluster_tp_pct, cluster_max_hold_secs
             FROM control WHERE id = true",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok((
            row.mode,
            row.killed,
            row.copy_allow_v4,
            row.copy_allow_v2,
            row.float_rebalance_enabled,
            row.copy_solo_enabled,
            row.copy_cluster_enabled,
            row.copy_fast_path,
            RiskLimitsOverride {
                max_concurrent_positions: row
                    .max_concurrent_positions
                    .and_then(|v| u32::try_from(v).ok()),
                max_total_at_risk_weth: row.max_total_at_risk_weth,
                per_token_max_weth: row.per_token_max_weth,
                daily_loss_breaker_weth: row.daily_loss_breaker_weth,
            },
            ClusterParams {
                scout_weth: row.cluster_scout_weth,
                confirm_weth: row.cluster_confirm_weth,
                window_secs: u64::try_from(row.cluster_window_secs).unwrap_or(30),
                neo_min_buy_weth: row.cluster_neo_min_buy_weth,
                tp_mult: row.cluster_tp_mult,
                tp_pct: row.cluster_tp_pct,
                max_hold_secs: row.cluster_max_hold_secs,
            },
        ))
    }

    /// Persist a risk-limit override (A7, migration `0026`). Each field is
    /// `Some(value)` to set it or `None` to reset that field back to the
    /// `Config` default — a one-column `SET x = NULL`, per-field, not an
    /// all-or-nothing reset. Written before the in-memory copy, same
    /// durable-first ordering as `set_control_mode`/`set_control_killed`.
    pub async fn set_control_risk_limits(&self, limits: &RiskLimitsOverride) -> Result<()> {
        sqlx::query(
            "UPDATE control
             SET max_concurrent_positions = $1, max_total_at_risk_weth = $2,
                 per_token_max_weth = $3, daily_loss_breaker_weth = $4, updated_at = now()
             WHERE id = true",
        )
        .bind(limits.max_concurrent_positions.map(|v| v as i32))
        .bind(limits.max_total_at_risk_weth)
        .bind(limits.per_token_max_weth)
        .bind(limits.daily_loss_breaker_weth)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Persist cluster strategy knobs (migrations `0043` / `0046`). Written
    /// before the in-memory copy, same durable-first ordering as other control
    /// setters.
    pub async fn set_control_cluster_params(&self, p: &ClusterParams) -> Result<()> {
        sqlx::query(
            "UPDATE control SET cluster_scout_weth = $1, cluster_confirm_weth = $2,
             cluster_window_secs = $3, cluster_neo_min_buy_weth = $4,
             cluster_tp_mult = $5, cluster_tp_pct = $6, cluster_max_hold_secs = $7,
             updated_at = now()
             WHERE id = true",
        )
        .bind(p.scout_weth)
        .bind(p.confirm_weth)
        .bind(p.window_secs as i32)
        .bind(p.neo_min_buy_weth)
        .bind(p.tp_mult)
        .bind(p.tp_pct)
        .bind(p.max_hold_secs)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Persist the execution mode (written before the in-memory atomic is
    /// updated, so a crash can't lose it).
    pub async fn set_control_mode(&self, mode: &str) -> Result<()> {
        sqlx::query("UPDATE control SET mode = $1, updated_at = now() WHERE id = true")
            .bind(mode)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Persist the kill flag (written before the in-memory atomic).
    pub async fn set_control_killed(&self, killed: bool) -> Result<()> {
        sqlx::query("UPDATE control SET killed = $1, updated_at = now() WHERE id = true")
            .bind(killed)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Persist the V4 live admin toggle (migration `0023`, written
    /// before the in-memory atomic — same durable-first ordering as
    /// `set_control_mode`/`set_control_killed`).
    pub async fn set_control_copy_allow_v4(&self, enabled: bool) -> Result<()> {
        sqlx::query("UPDATE control SET copy_allow_v4 = $1, updated_at = now() WHERE id = true")
            .bind(enabled)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Persist the V2 live admin toggle (migration `0037`).
    pub async fn set_control_copy_allow_v2(&self, enabled: bool) -> Result<()> {
        sqlx::query("UPDATE control SET copy_allow_v2 = $1, updated_at = now() WHERE id = true")
            .bind(enabled)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Persist the autorebalancer admin toggle (migration `0038`).
    pub async fn set_control_float_rebalance_enabled(&self, enabled: bool) -> Result<()> {
        sqlx::query(
            "UPDATE control SET float_rebalance_enabled = $1, updated_at = now() WHERE id = true",
        )
        .bind(enabled)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Persist the solo-copy admin toggle (migration `0040`).
    pub async fn set_control_copy_solo_enabled(&self, enabled: bool) -> Result<()> {
        sqlx::query(
            "UPDATE control SET copy_solo_enabled = $1, updated_at = now() WHERE id = true",
        )
        .bind(enabled)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Persist the cluster-mode admin toggle (migration `0040`).
    pub async fn set_control_copy_cluster_enabled(&self, enabled: bool) -> Result<()> {
        sqlx::query(
            "UPDATE control SET copy_cluster_enabled = $1, updated_at = now() WHERE id = true",
        )
        .bind(enabled)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Persist the feed fast-path admin toggle (migration `0040`).
    pub async fn set_control_copy_fast_path(&self, enabled: bool) -> Result<()> {
        sqlx::query("UPDATE control SET copy_fast_path = $1, updated_at = now() WHERE id = true")
            .bind(enabled)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Venue-filtered registry lookup — used by `PositionRoute::from_v2` so a
    /// newer V3/V4 row for the same token cannot shadow the V2 pair we opened on.
    pub async fn get_venue_registry_by_venue(
        &self,
        token_address: &str,
        venue: &str,
    ) -> Result<Option<crate::venues::RouteDescriptor>> {
        let row: Option<(serde_json::Value,)> = sqlx::query_as(
            "SELECT route_json FROM venue_registry
             WHERE token_address = $1 AND venue = $2
             LIMIT 1",
        )
        .bind(token_address)
        .bind(venue)
        .fetch_optional(&self.pool)
        .await?;
        Ok(match row {
            Some((json,)) => Some(serde_json::from_value(json)?),
            None => None,
        })
    }

    // ---- Funding-source resolution (M2) ------------------------------------

    /// The cached first-funder of `wallet`, or `None` if we haven't resolved it
    /// yet. Lets the resolver skip a redundant Transfers-API call for a wallet
    /// (originator) whose funder is already known — funders are immutable, so a
    /// hit is always valid.
    pub async fn get_funding_edge(&self, wallet: &str) -> Result<Option<String>> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT funder FROM wallet_funding_edges WHERE wallet = $1")
                .bind(wallet)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(funder,)| funder))
    }

    /// Cache `wallet`'s first funder. Write-once: a wallet's first inbound
    /// ETH/WETH source never changes, so a re-resolve (retried task, or the
    /// same wallet buying a second launch) is a no-op via ON CONFLICT. Both
    /// addresses are stored as given — callers lowercase at the boundary.
    pub async fn upsert_funding_edge(&self, wallet: &str, funder: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO wallet_funding_edges (wallet, funder)
             VALUES ($1,$2) ON CONFLICT (wallet) DO NOTHING",
        )
        .bind(wallet)
        .bind(funder)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    // ---- Deployer reputation (docs/EDGE-ANALYSIS.md §7) --------------------

    /// Self-growing deployer blocklist: `true` if `deployer` has EVER produced
    /// a confirmed rug in our own trade history — a position on one of its
    /// launches closed with `rug_liquidity`, `rug_sim`, `recon_missing_balance`,
    /// or `exit_unsellable`. Deliberately excludes `stop_loss`/`time_decay`/
    /// `tp_ladder`/`trailing`: those are entry-quality/exit-timing outcomes
    /// (§10) that have nothing to do with the deployer's intent — folding them
    /// in would blocklist deployers for launches that simply never got real
    /// buying interest, not for anything the deployer did.
    ///
    /// Computed live from `positions`/`launches` on every call rather than
    /// maintained as a separate mutable table: it's always in sync with the
    /// latest close (no backfill/migration step needed to "grow" it), and
    /// cheap at this data volume — see migration `0012` for the supporting
    /// indexes now that this runs on every launch, not just analytics.
    ///
    /// Deliberately does NOT use the (now-disabled) outcomes tracker's
    /// `died`/`rugged`/`survived`/`ran` labels — those aren't guaranteed to
    /// keep growing for new tokens (see EDGE-ANALYSIS's "outcomes tracker
    /// disabled" note), whereas `positions.close_reason` is generated for
    /// free on every trade we actually take and always keeps growing.
    ///
    /// Validated out-of-sample (§7): the one confirmed serial rugger found in
    /// our own 221-trade history rugged us 5/5 times with zero false
    /// positives; a live version of this check blocks every further launch
    /// from that same deployer before ever risking capital on it.
    pub async fn is_deployer_blocklisted(&self, deployer: &str) -> Result<bool> {
        let row: (bool,) = sqlx::query_as(
            "SELECT EXISTS (
                 SELECT 1 FROM positions p
                 JOIN launches l ON l.token_address = p.token_address
                 WHERE l.deployer = $1
                   AND p.close_reason IN ('rug_liquidity', 'rug_sim', 'recon_missing_balance', 'exit_unsellable')
             )",
        )
        .bind(deployer)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }

    // ---- Copytrade roster (2026-07-23 pivot, M1) ---------------------------
    // See docs/superpowers/plans/2026-07-23-copytrade-follower.md "Runtime-
    // editable roster". Mirrors the `control` table's DB-first pattern:
    // `seed_leaders` (idempotent, `COPY_LEADERS` boot seed, never overwrites
    // an operator edit) vs `upsert_leader` (M4 admin edit, DOES overwrite).

    /// Seed the roster from `COPY_LEADERS` on boot. `ON CONFLICT DO NOTHING`
    /// per row — an operator's dashboard edit (M4) in a prior run must never
    /// be clobbered by a stale env var on the next restart, same contract as
    /// `ControlState::load`'s config-seeds-once-then-DB-wins pattern.
    pub async fn seed_leaders(&self, leaders: &[LeaderConfig]) -> Result<()> {
        for l in leaders {
            sqlx::query(
                "INSERT INTO leaders (address, handle, enabled, size_weth, mc_floor_weth, mc_ceiling_weth, min_buy_weth, exit_mode, copy_gate_enabled, max_revm_price_gap_bps, max_haircut_bps, prevent_reentry, personal_tp_mult, personal_tp_pct, max_hold_secs, stop_loss_enabled, copy_role)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17) ON CONFLICT (address) DO NOTHING",
            )
            .bind(&l.address)
            .bind(&l.handle)
            .bind(l.enabled)
            .bind(l.size_weth)
            .bind(l.mc_floor_weth)
            .bind(l.mc_ceiling_weth)
            .bind(l.min_buy_weth)
            .bind(&l.exit_mode)
            .bind(l.copy_gate_enabled)
            .bind(l.max_revm_price_gap_bps)
            .bind(l.max_haircut_bps)
            .bind(l.prevent_reentry)
            .bind(l.personal_tp_mult)
            .bind(l.personal_tp_pct)
            .bind(l.max_hold_secs)
            .bind(l.stop_loss_enabled)
            .bind(&l.copy_role)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// Add or fully replace one leader's config (M4 admin `POST
    /// /control/leaders`) — unlike `seed_leaders`, this DOES overwrite an
    /// existing row (an explicit operator edit, not a boot-time default).
    pub async fn upsert_leader(&self, l: &LeaderConfig) -> Result<()> {
        sqlx::query(
            "INSERT INTO leaders (address, handle, enabled, size_weth, mc_floor_weth, mc_ceiling_weth, min_buy_weth, exit_mode, copy_gate_enabled, max_revm_price_gap_bps, max_haircut_bps, prevent_reentry, personal_tp_mult, personal_tp_pct, max_hold_secs, stop_loss_enabled, copy_role, updated_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17, now())
             ON CONFLICT (address) DO UPDATE SET
                 handle = EXCLUDED.handle,
                 enabled = EXCLUDED.enabled,
                 size_weth = EXCLUDED.size_weth,
                 mc_floor_weth = EXCLUDED.mc_floor_weth,
                 mc_ceiling_weth = EXCLUDED.mc_ceiling_weth,
                 min_buy_weth = EXCLUDED.min_buy_weth,
                 exit_mode = EXCLUDED.exit_mode,
                 copy_gate_enabled = EXCLUDED.copy_gate_enabled,
                 max_revm_price_gap_bps = EXCLUDED.max_revm_price_gap_bps,
                 max_haircut_bps = EXCLUDED.max_haircut_bps,
                 prevent_reentry = EXCLUDED.prevent_reentry,
                 personal_tp_mult = EXCLUDED.personal_tp_mult,
                 personal_tp_pct = EXCLUDED.personal_tp_pct,
                 max_hold_secs = EXCLUDED.max_hold_secs,
                 stop_loss_enabled = EXCLUDED.stop_loss_enabled,
                 copy_role = EXCLUDED.copy_role,
                 updated_at = now()",
        )
        .bind(&l.address)
        .bind(&l.handle)
        .bind(l.enabled)
        .bind(l.size_weth)
        .bind(l.mc_floor_weth)
        .bind(l.mc_ceiling_weth)
        .bind(l.min_buy_weth)
        .bind(&l.exit_mode)
            .bind(l.copy_gate_enabled)
            .bind(l.max_revm_price_gap_bps)
            .bind(l.max_haircut_bps)
            .bind(l.prevent_reentry)
            .bind(l.personal_tp_mult)
            .bind(l.personal_tp_pct)
            .bind(l.max_hold_secs)
            .bind(l.stop_loss_enabled)
            .bind(&l.copy_role)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every roster row (enabled or not) — `RosterState::load` builds its
    /// in-memory mirror from this. `::float8` casts required — see this
    /// file's top-of-file `NUMERIC` decode note. Named `FromRow` rather than
    /// a tuple: sqlx's tuple impls stop at 16 columns and this select is 17
    /// (migration `0044` added `copy_role`).
    pub async fn list_leaders(&self) -> Result<Vec<LeaderConfig>> {
        #[derive(sqlx::FromRow)]
        struct LeaderRow {
            address: String,
            handle: String,
            enabled: bool,
            size_weth: f64,
            mc_floor_weth: Option<f64>,
            mc_ceiling_weth: Option<f64>,
            min_buy_weth: f64,
            exit_mode: String,
            copy_gate_enabled: bool,
            max_revm_price_gap_bps: i32,
            max_haircut_bps: i32,
            prevent_reentry: bool,
            personal_tp_mult: f64,
            personal_tp_pct: i32,
            max_hold_secs: Option<i32>,
            stop_loss_enabled: bool,
            copy_role: String,
        }

        let rows: Vec<LeaderRow> = sqlx::query_as(
            "SELECT address, handle, enabled, size_weth::float8, mc_floor_weth::float8,
                    mc_ceiling_weth::float8, min_buy_weth::float8, exit_mode,
                    copy_gate_enabled, max_revm_price_gap_bps, max_haircut_bps,
                    prevent_reentry, personal_tp_mult::float8, personal_tp_pct::int,
                    max_hold_secs::int, stop_loss_enabled, copy_role
             FROM leaders ORDER BY added_at",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| LeaderConfig {
                address: r.address,
                handle: r.handle,
                enabled: r.enabled,
                size_weth: r.size_weth,
                mc_floor_weth: r.mc_floor_weth,
                mc_ceiling_weth: r.mc_ceiling_weth,
                min_buy_weth: r.min_buy_weth,
                exit_mode: r.exit_mode,
                copy_gate_enabled: r.copy_gate_enabled,
                max_revm_price_gap_bps: r.max_revm_price_gap_bps,
                max_haircut_bps: r.max_haircut_bps,
                prevent_reentry: r.prevent_reentry,
                personal_tp_mult: r.personal_tp_mult,
                personal_tp_pct: r.personal_tp_pct,
                max_hold_secs: r.max_hold_secs,
                stop_loss_enabled: r.stop_loss_enabled,
                copy_role: r.copy_role,
            })
            .collect())
    }

    /// Enable/disable without deleting (M4 admin toggle) — keeps history +
    /// stats; see the plan's "Safety semantic" note: disabling stops NEW
    /// entries but never abandons an already-open position.
    /// Recorded config changes, newest first — see migration `0030`. Answers
    /// "was this leader actually being watched at time T", which
    /// `leaders.updated_at` cannot: it keeps only the latest write, so a
    /// disable followed by a re-enable leaves no trace.
    pub async fn leader_config_events(
        &self,
        address: Option<&str>,
        limit: i64,
    ) -> Result<Vec<LeaderConfigEvent>> {
        Ok(sqlx::query_as(
            "SELECT extract(epoch from at)::bigint AS at_unix, address, handle, action, enabled, changed
             FROM leader_config_events
             WHERE ($1::text IS NULL OR address = $1)
             ORDER BY at DESC, id DESC
             LIMIT $2",
        )
        .bind(address)
        .bind(limit.clamp(1, 1_000))
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn set_leader_enabled(&self, address: &str, enabled: bool) -> Result<()> {
        sqlx::query("UPDATE leaders SET enabled = $2, updated_at = now() WHERE address = $1")
            .bind(address)
            .bind(enabled)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Remove from the roster entirely (M4 admin `DELETE`). Never touches
    /// `positions.entry_leader` (no FK — see migration `0014`'s doc
    /// comment), so a removed leader's historical PnL stays attributed.
    pub async fn delete_leader(&self, address: &str) -> Result<()> {
        sqlx::query("DELETE FROM leaders WHERE address = $1")
            .bind(address)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Attribute an already-open position to the roster wallet that
    /// triggered it. A follow-up write (like `add_to_position`), not part of
    /// `open_position`'s own signature — keeps that function's many existing
    /// callers untouched; see `copytrade::copy_enter`.
    pub async fn set_position_entry_leader(&self, position_id: i64, leader: &str) -> Result<()> {
        sqlx::query("UPDATE positions SET entry_leader = $2 WHERE id = $1")
            .bind(position_id)
            .bind(leader)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Running copytrade managers for one exact leader/token pair. Scout and
    /// manual positions have `entry_leader IS NULL` and are intentionally
    /// excluded so a roster wallet can never close an unattributed position.
    pub async fn open_position_ids_for_leader_token(
        &self,
        token: &str,
        leader: &str,
    ) -> Result<Vec<i64>> {
        let rows: Vec<(i64,)> = sqlx::query_as(
            "SELECT id FROM positions
             WHERE token_address = $1 AND entry_leader = $2 AND state <> 'closed'
             ORDER BY id",
        )
        .bind(token)
        .bind(leader)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    /// Open `cluster_hold` bags where `peer_wallet` is the *other* cluster
    /// wallet (not `entry_leader`). Used so a peer sell can dispatch
    /// `LeaderSell` to the bag — see migration `0045`.
    pub async fn open_cluster_peer_position_ids(
        &self,
        token: &str,
        peer_wallet: &str,
    ) -> Result<Vec<i64>> {
        let rows: Vec<(i64,)> = sqlx::query_as(
            "SELECT id FROM positions
             WHERE token_address = $1
               AND cluster_peer_wallet = $2
               AND exit_policy = 'cluster_hold'
               AND state <> 'closed'
             ORDER BY id",
        )
        .bind(token)
        .bind(peer_wallet)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    /// Has this leader/token pair EVER had a position (open or closed)? Feeds
    /// `LeaderConfig::prevent_reentry` — a stronger guard than
    /// `has_open_position_for_leader_token`, which only sees currently-open
    /// ones and would happily let a closed-out token be re-bought.
    pub async fn has_any_position_for_leader_token(
        &self,
        token: &str,
        leader: &str,
    ) -> Result<bool> {
        let (exists,): (bool,) = sqlx::query_as(
            "SELECT EXISTS(
                 SELECT 1 FROM positions
                 WHERE token_address = $1 AND entry_leader = $2
             )",
        )
        .bind(token)
        .bind(leader)
        .fetch_one(&self.pool)
        .await?;
        Ok(exists)
    }

    /// Most recent position (open or closed) for this leader/token pair, for
    /// display-only attribution on a `leader_trades` sell row — see
    /// `copytrade::watcher::handle_sell`. Not used for any exit-mirroring
    /// decision (that stays on `open_position_ids_for_leader_token`, which is
    /// scoped to reachable OPEN positions only).
    pub async fn latest_position_id_for_leader_token(
        &self,
        token: &str,
        leader: &str,
    ) -> Result<Option<i64>> {
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT id FROM positions
             WHERE token_address = $1 AND entry_leader = $2
             ORDER BY id DESC
             LIMIT 1",
        )
        .bind(token)
        .bind(leader)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(id,)| id))
    }

    pub async fn has_open_position_for_leader_token(
        &self,
        token: &str,
        leader: &str,
    ) -> Result<bool> {
        let (exists,): (bool,) = sqlx::query_as(
            "SELECT EXISTS(
                 SELECT 1 FROM positions
                 WHERE token_address = $1 AND entry_leader = $2 AND state <> 'closed'
             )",
        )
        .bind(token)
        .bind(leader)
        .fetch_one(&self.pool)
        .await?;
        Ok(exists)
    }

    /// Any open position on this token (any `entry_leader`, including scout /
    /// unattributed). Used by cluster fan-out `AlreadyPositioned` gating.
    pub async fn has_open_position_for_token(&self, token: &str) -> Result<bool> {
        let (exists,): (bool,) = sqlx::query_as(
            "SELECT EXISTS(
                 SELECT 1 FROM positions
                 WHERE token_address = $1 AND state <> 'closed'
             )",
        )
        .bind(token)
        .fetch_one(&self.pool)
        .await?;
        Ok(exists)
    }

    /// Open position ids for a token regardless of entry leader (cluster
    /// confirm scale-in looks up the scout position by token alone).
    pub async fn open_position_ids_for_token(&self, token: &str) -> Result<Vec<i64>> {
        let rows: Vec<(i64,)> = sqlx::query_as(
            "SELECT id FROM positions
             WHERE token_address = $1 AND state <> 'closed'
             ORDER BY id",
        )
        .bind(token)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    /// Per-leader live status for the admin `GET /control/leaders` view
    /// (plan's "list roster + per-leader params + live status" bullet):
    /// currently-open position count and realized PnL summed across that
    /// leader's closed positions. Keyed by `positions.entry_leader`, so a
    /// leader removed from the roster (`delete_leader` never touches this
    /// column) still shows its historical PnL if looked up directly — this
    /// method is only ever called for addresses still in the roster today.
    pub async fn leader_stats(&self, address: &str) -> Result<(i64, f64)> {
        let (open_count,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM positions WHERE entry_leader = $1 AND state <> 'closed'",
        )
        .bind(address)
        .fetch_one(&self.pool)
        .await?;
        let (realized_pnl_weth,): (f64,) = sqlx::query_as(
            "SELECT coalesce(sum(weth_out - size_weth_in), 0)::float8 FROM positions
             WHERE entry_leader = $1 AND state = 'closed'",
        )
        .bind(address)
        .fetch_one(&self.pool)
        .await?;
        Ok((open_count, realized_pnl_weth))
    }

    /// Persist one fill-quality shadow record (see `copytrade::shadow`).
    pub async fn record_leader_trade(&self, t: &NewLeaderTrade) -> Result<i64> {
        let row: (i64,) = sqlx::query_as(
            "INSERT INTO leader_trades
                 (leader, token, side, actionable, leader_price_weth, leader_mc_weth,
                  leader_size_weth, our_mark_price_weth, our_revm_price_weth, haircut_bps,
                  slippage_bps, latency_ms, our_size_weth, gas_weth, position_id, tx_hash,
                  gate_reason, ws_arrival_ms, ws_to_receipt_ms, ws_to_classified_ms,
                  ws_to_decision_ms, ws_to_sim_ms, ws_to_position_ms, ws_to_mark_ms, venue,
                  resolve_source, route_confidence, leader_token_amount, route_json,
                  route_plan_json, route_plan_reason,
                  ws_to_plan_ms, plan_to_sim_ms, prefetch_duration_us, evm_duration_us,
                  plan_sim_buy_ok, plan_sim_sell_ok, plan_sim_tokens_out,
                  plan_sim_haircut_bps, plan_sim_block, plan_sim_duration_us, plan_sim_reason,
                  leader_tx_to, leader_tx_selector, leader_unlocker, execution_surface_json,
                  detect_source, ws_to_broadcast_ms)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,$25,$26,$27,$28,$29,$30,$31,$32,$33,$34,$35,$36,$37,$38,$39,$40,$41,$42,$43,$44,$45,$46,$47,$48)
             RETURNING id",
        )
        .bind(&t.leader)
        .bind(&t.token)
        .bind(&t.side)
        .bind(t.actionable)
        .bind(t.leader_price_weth)
        .bind(t.leader_mc_weth)
        .bind(t.leader_size_weth)
        .bind(t.our_mark_price_weth)
        .bind(t.our_revm_price_weth)
        .bind(t.haircut_bps)
        .bind(t.slippage_bps)
        .bind(t.latency_ms)
        .bind(t.our_size_weth)
        .bind(t.gas_weth)
        .bind(t.position_id)
        .bind(&t.tx_hash)
        .bind(&t.gate_reason)
        .bind(t.ws_arrival_ms)
        .bind(t.ws_to_receipt_ms)
        .bind(t.ws_to_classified_ms)
        .bind(t.ws_to_decision_ms)
        .bind(t.ws_to_sim_ms)
        .bind(t.ws_to_position_ms)
        .bind(t.ws_to_mark_ms)
        .bind(&t.venue)
        .bind(&t.resolve_source)
        .bind(&t.route_confidence)
        .bind(t.leader_token_amount)
        .bind(&t.route_json)
        .bind(&t.route_plan_json)
        .bind(&t.route_plan_reason)
        // Plan 2 (migration `0032`)
        .bind(t.ws_to_plan_ms)
        .bind(t.plan_to_sim_ms)
        .bind(t.prefetch_duration_us)
        .bind(t.evm_duration_us)
        .bind(t.plan_sim_buy_ok)
        .bind(t.plan_sim_sell_ok)
        .bind(&t.plan_sim_tokens_out)
        .bind(t.plan_sim_haircut_bps)
        .bind(t.plan_sim_block)
        .bind(t.plan_sim_duration_us)
        .bind(&t.plan_sim_reason)
        // Launchpad surfaces (migration `0035`)
        .bind(&t.leader_tx_to)
        .bind(&t.leader_tx_selector)
        .bind(&t.leader_unlocker)
        .bind(&t.execution_surface_json)
        // Latency source (migration `0039`)
        .bind(&t.detect_source)
        // Fast-path broadcast (migration `0042`)
        .bind(t.ws_to_broadcast_ms)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }

    /// B3 (2026-07-26 plan, migration `0028`): the leader's own remaining
    /// token balance for `(leader, token)`, reconstructed by summing every
    /// `leader_trades` row's `leader_token_amount` (buys positive, sells
    /// negative) ever logged for that pair — buy/sell rows with a NULL
    /// amount (pre-migration history, or a trade whose amount couldn't be
    /// computed) contribute nothing, which is the fail-safe direction: an
    /// undercounted balance only makes the caller MORE likely to hit the
    /// "no usable history" case and fall back to a full-exit mirror, never
    /// a wrong non-100 percentage. Called BEFORE the current sell's own row
    /// is inserted, so the result is "balance immediately before this sell".
    /// Can go negative on a buggy/incomplete history (e.g. we started
    /// watching mid-position) — callers must treat `<= 0.0` as "no usable
    /// baseline", not a real short position.
    pub async fn leader_token_balance(&self, leader: &str, token: &str) -> Result<f64> {
        let row: (f64,) = sqlx::query_as(
            "SELECT COALESCE(SUM(
                 CASE WHEN side = 'buy' THEN leader_token_amount
                      WHEN side = 'sell' THEN -leader_token_amount
                      ELSE 0 END
             ), 0)::float8
             FROM leader_trades
             WHERE leader = $1 AND token = $2 AND leader_token_amount IS NOT NULL",
        )
        .bind(leader)
        .bind(token)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }

    /// Link a durably-recorded observed trade to the position it opened. The
    /// trade row is inserted before entry, so a restart cannot erase the
    /// observation merely because later enrichment did not finish.
    /// `ws_to_tx_sent_ms` (A6, 2026-07-26 copytrade-paper-to-live plan) is
    /// `None` for a paper entry — there is nothing to send — and `Some` for
    /// a live entry, measuring ws-arrival to `execute_buy` returning.
    pub async fn set_leader_trade_position(
        &self,
        trade_id: i64,
        position_id: Option<i64>,
        ws_to_position_ms: Option<i64>,
        ws_to_tx_sent_ms: Option<i64>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE leader_trades
             SET position_id = $2, ws_to_position_ms = $3, ws_to_tx_sent_ms = $4
             WHERE id = $1",
        )
        .bind(trade_id)
        .bind(position_id)
        .bind(ws_to_position_ms)
        .bind(ws_to_tx_sent_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// B2 (2026-07-26 plan, migration `0027`): link a `leader_trades` row to
    /// the confirm-mode proposal it produced — the pending-entry analogue of
    /// `set_leader_trade_position` for the "parked for a human decision, no
    /// position (yet)" case.
    pub async fn set_leader_trade_pending(&self, trade_id: i64, pending_id: i64) -> Result<()> {
        sqlx::query("UPDATE leader_trades SET pending_entry_id = $2 WHERE id = $1")
            .bind(trade_id)
            .bind(pending_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Approve-time lookup: the `leader_trades` row linked to a confirm-mode
    /// pending entry (via `pending_entry_id`). Carries the V4 `route_plan_json`
    /// Task 9 stored at propose so `server::approve_entry` can call
    /// `copy_v4_live_enter` instead of inventing a V3 pool path.
    ///
    /// `plan_sim_*` columns are Plan-2 warm shadow telemetry only — approve
    /// must cold-re-sim for authorization, never treat these as the gate fill.
    pub async fn get_leader_trade_for_pending(
        &self,
        pending_id: i64,
    ) -> Result<Option<PendingCopyRouteContext>> {
        let row = sqlx::query_as::<_, PendingCopyRouteRow>(
            "SELECT venue, route_plan_json, our_size_weth::float8,
                    plan_sim_buy_ok, plan_sim_sell_ok, plan_sim_tokens_out,
                    plan_sim_haircut_bps
             FROM leader_trades
             WHERE pending_entry_id = $1
             ORDER BY id DESC
             LIMIT 1",
        )
        .bind(pending_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| PendingCopyRouteContext {
            venue: r.venue,
            route_plan_json: r.route_plan_json,
            our_size_weth: r.our_size_weth,
            plan_sim_buy_ok: r.plan_sim_buy_ok,
            plan_sim_sell_ok: r.plan_sim_sell_ok,
            plan_sim_tokens_out: r.plan_sim_tokens_out,
            plan_sim_haircut_bps: r.plan_sim_haircut_bps,
        }))
    }

    /// Relabel an already-durable `actionable: true` trade row as rejected
    /// after the fact — for the one case that can only be known post-gate:
    /// `copy_enter` returning `DuplicateOpenPosition` because a prior buy of
    /// the same leader/token already has an open position (the leader
    /// buying the same token multiple times while we still hold from the
    /// first). Without this, that row sits in the dashboard forever looking
    /// like an unexplained actionable buy with no linked position.
    pub async fn mark_leader_trade_rejected(&self, trade_id: i64, reason: &str) -> Result<()> {
        sqlx::query("UPDATE leader_trades SET actionable = false, gate_reason = $2 WHERE id = $1")
            .bind(trade_id)
            .bind(reason)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Complete noncritical mark/feed-lag enrichment after the observed trade
    /// has already been made durable.
    pub async fn complete_leader_trade_enrichment(
        &self,
        trade_id: i64,
        our_mark_price_weth: Option<f64>,
        slippage_bps: Option<f64>,
        latency_ms: Option<i64>,
        ws_to_mark_ms: Option<i64>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE leader_trades
             SET our_mark_price_weth = $2, slippage_bps = $3, latency_ms = $4,
                 ws_to_mark_ms = $5
             WHERE id = $1",
        )
        .bind(trade_id)
        .bind(our_mark_price_weth)
        .bind(slippage_bps)
        .bind(latency_ms)
        .bind(ws_to_mark_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Recent observed leader trades — the "copied trade" dashboard view
    /// (M4): the leader's OWN fill next to our own resulting position, not
    /// just our side of it. `LEFT JOIN` (not `JOIN`) because most rows never
    /// open a position (dust/filtered, or a sell) — `position_state` stays
    /// `None` for those, same as `position_id` in `leader_trades` itself.
    /// Optionally scoped to one leader address; newest first, page of
    /// `limit` rows starting at `offset`. Returns `(page, total_matching)`
    /// so the dashboard can render page controls without a second round-trip
    /// from the browser.
    #[allow(clippy::type_complexity)]
    pub async fn list_leader_trades(
        &self,
        leader: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<LeaderTradeView>, i64)> {
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::bigint
             FROM leader_trades lt
             WHERE ($1::text IS NULL OR lt.leader = $1)
               AND (lt.side <> 'sell' OR lt.position_id IS NOT NULL)",
        )
        .bind(leader)
        .fetch_one(&self.pool)
        .await?;

        let rows: Vec<LeaderTradeRow> = sqlx::query_as(
            "SELECT lt.id, lt.leader, ld.handle AS leader_handle, lt.token, lt.side, lt.actionable,
                    lt.leader_price_weth::float8, lt.leader_mc_weth::float8,
                    lt.leader_size_weth::float8,
                    lt.our_mark_price_weth::float8, lt.our_revm_price_weth::float8,
                    lt.haircut_bps, lt.slippage_bps::float8, lt.our_size_weth::float8,
                    lt.position_id, p.state AS position_state, lt.latency_ms, lt.tx_hash, lt.gate_reason,
                    lt.ws_arrival_ms, lt.ws_to_receipt_ms, lt.ws_to_classified_ms,
                    lt.ws_to_decision_ms, lt.ws_to_sim_ms, lt.ws_to_position_ms,
                    lt.ws_to_mark_ms, lt.ws_to_tx_sent_ms, lt.pending_entry_id,
                    extract(epoch from lt.created_at)::bigint AS created_at_unix,
                    lt.venue, lt.resolve_source, lt.route_confidence, l2.token_symbol
             FROM leader_trades lt
             LEFT JOIN positions p ON p.id = lt.position_id
             LEFT JOIN launches l2 ON l2.token_address = lt.token
             LEFT JOIN leaders ld ON ld.address = lt.leader
             WHERE ($1::text IS NULL OR lt.leader = $1)
               AND (lt.side <> 'sell' OR lt.position_id IS NOT NULL)
             ORDER BY lt.created_at DESC
             LIMIT $2 OFFSET $3",
        )
        .bind(leader)
        .bind(limit)
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await?;
        Ok((
            rows.into_iter()
                .map(|row| LeaderTradeView {
                    id: row.id,
                    leader: row.leader,
                    leader_handle: row.leader_handle,
                    token: row.token,
                    side: row.side,
                    actionable: row.actionable,
                    leader_price_weth: row.leader_price_weth,
                    leader_mc_weth: row.leader_mc_weth,
                    leader_size_weth: row.leader_size_weth,
                    our_mark_price_weth: row.our_mark_price_weth,
                    our_revm_price_weth: row.our_revm_price_weth,
                    haircut_bps: row.haircut_bps,
                    slippage_bps: row.slippage_bps,
                    our_size_weth: row.our_size_weth,
                    position_id: row.position_id,
                    position_state: row.position_state,
                    latency_ms: row.latency_ms,
                    tx_hash: row.tx_hash,
                    gate_reason: row.gate_reason,
                    ws_arrival_ms: row.ws_arrival_ms,
                    ws_to_receipt_ms: row.ws_to_receipt_ms,
                    ws_to_classified_ms: row.ws_to_classified_ms,
                    ws_to_decision_ms: row.ws_to_decision_ms,
                    ws_to_sim_ms: row.ws_to_sim_ms,
                    ws_to_position_ms: row.ws_to_position_ms,
                    ws_to_mark_ms: row.ws_to_mark_ms,
                    ws_to_tx_sent_ms: row.ws_to_tx_sent_ms,
                    pending_entry_id: row.pending_entry_id,
                    created_at_unix: row.created_at_unix,
                    venue: row.venue,
                    resolve_source: row.resolve_source,
                    route_confidence: row.route_confidence,
                    token_symbol: row.token_symbol,
                })
                .collect(),
            total,
        ))
    }

    /// Persist one cluster audit row (migration `0041`). Callers that skip a
    /// cluster signal MUST pass `event_type = "skip"` and a concrete
    /// `skip_reason` — silent drops defeat the purpose of this table.
    pub async fn insert_cluster_event(&self, e: &NewClusterEvent) -> Result<i64> {
        let row: (i64,) = sqlx::query_as(
            "INSERT INTO cluster_events
                 (timestamp_ms, token, leader_wallet, leader_handle, tx_hash,
                  event_type, skip_reason, size_eth, venue, ws_to_broadcast_ms,
                  block_lag, cluster_window_id)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
             RETURNING id::bigint",
        )
        .bind(e.timestamp_ms)
        .bind(&e.token)
        .bind(&e.leader_wallet)
        .bind(&e.leader_handle)
        .bind(&e.tx_hash)
        .bind(&e.event_type)
        .bind(&e.skip_reason)
        .bind(e.size_eth)
        .bind(&e.venue)
        .bind(e.ws_to_broadcast_ms)
        .bind(e.block_lag)
        .bind(&e.cluster_window_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }

    /// Newest-first cluster audit trail. Optional filters match the Cluster
    /// dashboard query surface (token / leader / event_type / skip_reason /
    /// timestamp_ms time range). `limit` is clamped to `[1, 1000]`.
    pub async fn list_cluster_events(
        &self,
        filter: &ClusterEventFilter,
    ) -> Result<Vec<ClusterEvent>> {
        Ok(sqlx::query_as(
            "SELECT id::bigint AS id, timestamp_ms, token, leader_wallet, leader_handle,
                    tx_hash, event_type, skip_reason, size_eth::float8, venue,
                    ws_to_broadcast_ms, block_lag, cluster_window_id,
                    extract(epoch from COALESCE(created_at, NOW()))::bigint AS created_at_unix
             FROM cluster_events
             WHERE ($1::text IS NULL OR token = $1)
               AND ($2::text IS NULL OR leader_wallet = $2)
               AND ($3::text IS NULL OR event_type = $3)
               AND ($4::text IS NULL OR skip_reason = $4)
               AND ($5::bigint IS NULL OR timestamp_ms >= $5)
               AND ($6::bigint IS NULL OR timestamp_ms <= $6)
             ORDER BY created_at DESC, id DESC
             LIMIT $7",
        )
        .bind(filter.token.as_deref())
        .bind(filter.leader_wallet.as_deref())
        .bind(filter.event_type.as_deref())
        .bind(filter.skip_reason.as_deref())
        .bind(filter.since_ms)
        .bind(filter.until_ms)
        .bind(filter.limit.clamp(1, 1_000))
        .fetch_all(&self.pool)
        .await?)
    }
}
