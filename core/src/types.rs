use serde::{Deserialize, Serialize};

/// A7 (2026-07-26 copytrade-paper-to-live plan): per-field exposure-cap
/// overrides, persisted on the single-row `control` table (migration
/// `0026`) the same way `mode`/`killed`/`copy_allow_v4` already are. `None`
/// in any field means "use the `Config`/env default for that field" — see
/// `execution::entry::ExposureLimits::from_control`. WETH-denominated (not
/// wei) to match every other dashboard-facing size field (e.g.
/// `leaders.size_weth`).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct RiskLimitsOverride {
    pub max_concurrent_positions: Option<u32>,
    pub max_total_at_risk_weth: Option<f64>,
    pub per_token_max_weth: Option<f64>,
    pub daily_loss_breaker_weth: Option<f64>,
}

/// Cluster strategy knobs (migrations `0043` / `0046`), persisted on the
/// single-row `control` table and editable from the Cluster dashboard.
/// Defaults match the migration column defaults and the research baseline.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClusterParams {
    pub scout_weth: f64,
    pub confirm_weth: f64,
    pub window_secs: u64,
    pub neo_min_buy_weth: f64,
    /// Personal-TP multiple snapshotted onto cluster bags (`cluster_hold`).
    pub tp_mult: f64,
    /// % of the bag to sell at `tp_mult` (remainder held for either wallet).
    pub tp_pct: i32,
    /// Stranded-capital backstop for cluster bags (seconds). Wider than global.
    pub max_hold_secs: i32,
}

impl Default for ClusterParams {
    fn default() -> Self {
        Self {
            scout_weth: 0.03,
            confirm_weth: 0.07,
            window_secs: 30,
            neo_min_buy_weth: 0.05,
            tp_mult: 3.0,
            tp_pct: 30,
            max_hold_secs: 28_800,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenLaunch {
    /// Lowercase hex (0x-prefixed). MUST be normalized to lowercase before
    /// persistence: this is the UNIQUE key and every FK joins on it, so mixed
    /// casing would break ON CONFLICT dedup and FK joins. Producers (detector)
    /// are responsible for lowercasing.
    pub token_address: String,
    pub pool_address: String,
    pub weth_is_token0: bool,
    pub fee_tier: u32,
    pub deployer: Option<String>,
    pub launch_block: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Verdict {
    pub token_address: String,
    pub passed: bool,
    pub reject_reason: Option<String>,
    pub haircut_bps: Option<u64>,
    /// % of total token supply held by the pool at gate time. `None` only when
    /// the gate errored before liquidity was fetched (see
    /// `safety::reject_verdict`). Recorded on every verdict (pass or reject) so
    /// the scorer's distribution term and future threshold tuning have real
    /// data, not just the hard-reject boolean.
    pub pool_supply_pct: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Score {
    pub token_address: String,
    /// Not persisted in the `scores` table (the dashboard already joins
    /// `launches` for it) — carried here purely so the WS broadcast is
    /// self-contained and consumers like the Telegram bot, which have no DB
    /// access, can build an explorer/chart link without a second lookup.
    pub pool_address: String,
    pub score: i32,
    pub buyer_count: i32,
    pub funding_sources: i32,
    pub top10_pct: Option<f64>,
    pub explanation: String,
    /// Everything below is also folded into `explanation` as a sentence (for
    /// the dashboard's plain-text history), but is repeated here as typed
    /// fields, not persisted to `scores`, purely so consumers like the
    /// Telegram bot can render an interpreted verdict per signal instead of
    /// re-parsing a log sentence with a regex.
    pub age_secs: u64,
    pub buyers_per_min: f64,
    pub buy_sell_ratio: f64,
    pub liquidity_growing: bool,
    /// False means "not measured in this phase" (see `scoring::ATTAINABLE_MAX`),
    /// NOT "measured and found lacking" — consumers must render these two
    /// cases differently or they mislead the reader into thinking something
    /// is wrong with the specific token.
    pub funding_resolved: bool,
    pub smart_wallets_in_first_10: u32,
    pub pool_supply_pct_at_gate: Option<u8>,
    /// From the safety verdict's honeypot simulation. Set by the caller
    /// (`pipeline::run`) — `scoring::score_token` doesn't have the verdict in
    /// scope, only the metrics accumulator.
    pub haircut_bps: Option<u64>,
}

/// A managed position (paper or live), mirroring the `positions` table.
///
/// UNIT CONVENTION: the money/price fields are all WETH-denominated `f64`
/// (ether, not wei) — `entry_price_weth`/`peak_price_weth` are WETH-per-token
/// prices, `size_weth_in`/`weth_out` are WETH amounts. The executor converts
/// its native wei (`u128`, from `Config`) to WETH at the store boundary. This
/// matches the existing `f64` price/return handling elsewhere; wei-level
/// precision is not needed for position accounting. `size_tokens` is a raw
/// token amount (also `f64`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Position {
    pub id: i64,
    pub token_address: String,
    pub mode: String,  // "paper" | "live"
    pub state: String, // "open" | "exiting" | "closed"
    pub entry_price_weth: f64,
    pub size_tokens: f64,
    pub size_weth_in: f64,
    pub weth_out: f64,
    pub peak_price_weth: Option<f64>,
    pub ladder_stage: i32,
    pub close_reason: Option<String>,
    /// `opened_at` as a Unix timestamp (seconds). Carried so the position
    /// manager can compute age for the time-decay exit after a crash-recovery
    /// respawn, without re-reading the row.
    pub opened_at_unix: i64,
    /// `"ladder"` (default; every non-copytrade and `mirror`/`backstop_only`
    /// position) or `"tp_half_hold"`. Snapshotted from the leader's config at
    /// open time (migration `0016`) — see that migration's doc comment for
    /// why this lives on the position, not looked up live from `leaders`.
    #[serde(default = "default_exit_policy")]
    pub exit_policy: String,
    /// Only set (both) for `exit_policy == "tp_half_hold"`.
    #[serde(default)]
    pub personal_tp_mult: Option<f64>,
    #[serde(default)]
    pub personal_tp_pct: Option<i32>,
    /// Immutable route snapshot (migration `0018`, part of the
    /// venue-agnostic copytrade plan): which venue this position's entry
    /// executed on. Only `"v3"` is ever set today (the only venue with an
    /// execution adapter) — carried as a string, not `VenueKind`, so
    /// `types` has no dependency on `venues`. The manager must use this
    /// snapshot rather than re-resolving the route while a position is
    /// open.
    #[serde(default = "default_route_venue")]
    pub route_venue: String,
    /// Time-decay ceiling snapshot in seconds (migration `0020`), copied from
    /// the entry leader's `max_hold_secs`. `None` = use the global
    /// `Config::max_hold_secs` (every non-copytrade position, and any leader
    /// without an override).
    #[serde(default)]
    pub max_hold_secs: Option<i32>,
    /// Whether the global stop-loss applies to this position (migration
    /// `0036`). Snapshotted from the entry leader's `stop_loss_enabled` at
    /// open — default `true` preserves pre-0036 behavior for every row.
    #[serde(default = "default_stop_loss_enabled")]
    pub stop_loss_enabled: bool,
    /// B4 (2026-07-26 plan, migration `0028`): cumulative NEW capital ever
    /// put into this position — the entry itself plus every leader-follow
    /// scale-in add — deliberately excluding TP1-continuation adds (those
    /// are self-funded from realized profit, not fresh risk; see
    /// `Config::tp1_add_reinvest_pct`'s doc comment). Compared against
    /// `leader.size_weth * Config::scale_in_max_mult` before a scale-in, so
    /// a conviction leader can be followed through many buys without an
    /// unbounded fresh-capital ceiling, while gains (which don't touch this
    /// field) are never capped. `0.0` and unused for every non-copytrade
    /// position.
    #[serde(default)]
    pub fresh_capital_weth: f64,
    /// Hex `PoolId` (`keccak256(abi.encode(PoolKey))`) snapshot for a V4
    /// position (`route_venue == "v4"`) — `None` for every V3/scanner row.
    /// C0 (2026-07-26 plan, migration `0029`): added when V4 paper
    /// positions folded into this table from the now-retired
    /// `v4_paper_positions`. The `PoolKey` itself is re-fetched from
    /// `v4_pools` (migration `0022`) when needed, not duplicated here.
    #[serde(default)]
    pub pool_id: Option<String>,
    /// Serialized `venues::route_plan::RoutePlanRecord` for a live V4
    /// position (migration `0033`). Required when `mode = 'live'` and
    /// `route_venue = 'v4'`; `None` for every V3 row and for paper V4
    /// rows that predate live execution.
    #[serde(default)]
    pub route_plan_json: Option<serde_json::Value>,
}

fn default_exit_policy() -> String {
    "ladder".to_string()
}

fn default_route_venue() -> String {
    "v3".to_string()
}

/// A single order attempt against a position, mirroring the `orders` table.
/// `tx_hash` is `None` for paper fills. Insert-time shape (no `id`/`requested_at`
/// — the DB assigns those); `Store::record_order` returns the generated id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewOrder {
    pub position_id: i64,
    pub side: String, // "buy" | "sell"
    pub mode: String, // "paper" | "live"
    pub tx_hash: Option<String>,
    pub status: String, // "pending" | "filled" | "failed" | "replaced"
    pub weth_amount: Option<f64>,
    pub token_amount: Option<f64>,
    pub fill_price_weth: Option<f64>,
    pub slippage_bps_used: Option<i64>,
    pub error: Option<String>,
    /// Gas cost of a live fill in WETH (`gasUsed * effectiveGasPrice`), `None`
    /// for paper. See migration `0011`.
    pub gas_weth: Option<f64>,
}

/// A proposed entry awaiting a human decision (M4 Task 4.4, confirm mode).
/// Mirrors the `pending_entries` table (migrations `0009`/`0010`/`0013`).
/// `score` / `funding_sources` are the checkpoint's entry signal, carried
/// through to `positions.entry_score`/`entry_funding_sources` on approval —
/// same semantics as `paper_enter`'s own params. `mc_weth` (migration `0013`)
/// mirrors that for `positions.entry_mc_weth` — see
/// `docs/EDGE-ANALYSIS.md` §13. `size_weth` is informational only
/// (the actual fill size is decided by `cfg.scout_entry_wei` at approval
/// time, not by this stored value — see `Store::insert_pending_entry`).
/// `position_id` is `None` until (if) an approval actually results in an open
/// position — see `Store::set_pending_entry_position`'s doc comment for why a
/// row can legitimately be `status == "approved"` with this still `None`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingEntry {
    pub id: i64,
    pub token_address: String,
    pub score: Option<i32>,
    pub funding_sources: Option<i32>,
    pub mc_weth: Option<f64>,
    pub size_weth: f64,
    pub status: String, // "pending" | "approved" | "rejected"
    pub created_at_unix: i64,
    pub position_id: Option<i64>,
    /// B2 (2026-07-26 copytrade-paper-to-live plan, migration `0027`):
    /// `Some` (all three together) for a copytrade-sourced proposal, `None`
    /// for a scanner-sourced one. `server::approve_entry` branches on this
    /// to call `execution::copy_live_enter` instead of `execution::live_enter`.
    pub leader: Option<String>,
    pub pool_address: Option<String>,
    pub weth_is_token0: Option<bool>,
}

/// A roster entry (2026-07-23 copytrade pivot), mirroring the `leaders`
/// table (migration `0014`). WETH-, not USD-, denominated throughout — see
/// that migration's doc comment for why (no on-chain USD oracle on this
/// chain, same reason `entry_mc_weth` is WETH-denominated).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeaderConfig {
    /// Lowercase 0x-prefixed — the primary key.
    pub address: String,
    pub handle: String,
    pub enabled: bool,
    /// Fixed per-copy size (locked decision #2 — not a fraction of the
    /// leader's own clip size).
    pub size_weth: f64,
    /// `None` = no floor.
    pub mc_floor_weth: Option<f64>,
    /// `None` = no ceiling.
    pub mc_ceiling_weth: Option<f64>,
    /// Dust filter, applied to the LEADER's observed buy size (not ours).
    pub min_buy_weth: f64,
    /// One of [`VALID_EXIT_MODES`] — see that constant's doc comment for
    /// what each value means. `"mirror"` is the default.
    pub exit_mode: String,
    /// Enable simulated-fill limits for this leader.
    #[serde(default = "default_copy_gate_enabled")]
    pub copy_gate_enabled: bool,
    /// Maximum simulated entry-price premium over the leader fill.
    #[serde(default = "default_max_revm_price_gap_bps")]
    pub max_revm_price_gap_bps: i32,
    /// Maximum simulated round-trip haircut.
    #[serde(default = "default_max_haircut_bps")]
    pub max_haircut_bps: i32,
    /// When true, refuse a new copy-entry for any token this leader has ever
    /// been copied into before (open OR closed) — a stronger guard than
    /// `open_copytrade_position`'s same-tick dedup, which only blocks a
    /// concurrently-open duplicate. Off by default.
    #[serde(default)]
    pub prevent_reentry: bool,
    /// `exit_mode == "tp_half_hold"` only: sell `personal_tp_pct`% once price
    /// first reaches this multiple of entry, then hold the remainder for a
    /// `LeaderSell` mirror (or a rug/stop-loss safety exit) — see
    /// `execution::manager::ExitPolicy::TpHalfHold`.
    #[serde(default = "default_personal_tp_mult")]
    pub personal_tp_mult: f64,
    #[serde(default = "default_personal_tp_pct")]
    pub personal_tp_pct: i32,
    /// Per-leader time-decay ceiling in seconds (migration `0020`). `None` =
    /// use the global `Config::max_hold_secs`, which is also what every
    /// non-copytrade position uses. Snapshotted onto the position at open
    /// time, so editing this never changes an already-open position.
    #[serde(default)]
    pub max_hold_secs: Option<i32>,
    /// When `false`, `decide_exit` skips the global stop-loss for positions
    /// opened under this leader (migration `0036`). Rug / liquidity /
    /// time-decay / LeaderSell still apply. Default `true`. Independent of
    /// `exit_mode` so e.g. `tp_half_hold` can hold through early chops.
    #[serde(default = "default_stop_loss_enabled")]
    pub stop_loss_enabled: bool,
    /// One of [`VALID_COPY_ROLES`] (migration `0044`). Controls whether an
    /// enabled leader is eligible for solo live-copy, cluster signal enter,
    /// or both. Default `"solo"` — existing rows keep today's behavior.
    #[serde(default = "default_copy_role")]
    pub copy_role: String,
}

fn default_copy_gate_enabled() -> bool {
    true
}

fn default_max_revm_price_gap_bps() -> i32 {
    2_500
}

fn default_max_haircut_bps() -> i32 {
    350
}

fn default_personal_tp_mult() -> f64 {
    2.0
}

fn default_personal_tp_pct() -> i32 {
    50
}

fn default_stop_loss_enabled() -> bool {
    true
}

fn default_copy_role() -> String {
    "solo".into()
}

/// Legal `leaders.copy_role` values (migration `0044`). Validated in
/// `server::upsert_leader` the same way [`VALID_EXIT_MODES`] is; `COPY_LEADERS`
/// env entries omit the field and default to `"solo"`.
pub const VALID_COPY_ROLES: [&str; 3] = ["solo", "cluster_signal", "both"];

/// The five legal `leaders.exit_mode` / dashboard `exit_mode` values (B3-0/
/// B3, 2026-07-26 plan). Validated identically in three places —
/// `copytrade::roster::parse_one_leader` (env grammar), `server::upsert_leader`
/// (dashboard), and this list — so a new value only ever needs adding here
/// plus those two call sites, not a fourth place to remember.
///
/// - `"mirror"` (default): our own TP/trailing/stop-loss ladder runs as
///   normal; a `LeaderSell` overrides it with a 100% exit. NOT "exit when the
///   leader exits" — see `ExitPolicy`'s doc comment.
/// - `"mirror_proportional"`: same, but a `LeaderSell` overrides with a
///   proportional exit (the fraction of their tracked position the leader
///   just sold) instead of always 100%.
/// - `"backstop_only"`: our own ladder only; leader sells are ignored
///   entirely (`mirrors_exits()` below is the only thing gating this).
/// - `"tp_half_hold"`: one personal-TP rung, then hold the rest for a
///   `LeaderSell` mirror or the time-decay backstop.
/// - `"follow_leader"`: our own ladder does not run at all (see
///   `execution::manager::ExitPolicy::FollowLeader`) — exits only on a
///   proportional `LeaderSell`, a safety backstop, or the stranded-capital
///   time-decay floor.
pub const VALID_EXIT_MODES: [&str; 5] = [
    "mirror",
    "mirror_proportional",
    "backstop_only",
    "tp_half_hold",
    "follow_leader",
];

impl LeaderConfig {
    /// Whether a `LeaderSell` should be mirrored at all. `!= "backstop_only"`
    /// rather than an explicit allow-list so a newly added mirroring variant
    /// (e.g. `mirror_proportional`, `follow_leader`) is correctly included by
    /// construction — see the B3-0 explicit test case for why this is worth
    /// pinning down rather than assuming.
    pub fn mirrors_exits(&self) -> bool {
        self.exit_mode != "backstop_only"
    }

    /// Whether a mirrored `LeaderSell` should carry a proportional `pct`
    /// (the fraction of the leader's own tracked position they just sold)
    /// rather than always the full-exit `100` every mode used before B3.
    /// `follow_leader` gets this unconditionally — a mode whose entire exit
    /// surface IS the leader's sell owes it an accurate mirror, not a blunt
    /// full-exit-on-first-trim. See `copytrade::watcher::handle_sell`.
    pub fn uses_proportional_mirror(&self) -> bool {
        matches!(
            self.exit_mode.as_str(),
            "mirror_proportional" | "follow_leader"
        )
    }

    /// The `positions.exit_policy` string to snapshot at entry — see
    /// `execution::manager::ExitPolicy::from_position`. Only `tp_half_hold`
    /// and `follow_leader` change the manager's ladder behavior; `mirror`,
    /// `mirror_proportional`, and `backstop_only` all run the same ladder
    /// (they differ only in whether/how a `LeaderSell` overrides it, which
    /// `uses_proportional_mirror`/`mirrors_exits` — not this — decide), so
    /// they all fall through to `"ladder"`.
    pub fn exit_policy_str(&self) -> &'static str {
        match self.exit_mode.as_str() {
            "tp_half_hold" => "tp_half_hold",
            "follow_leader" => "follow_leader",
            _ => "ladder",
        }
    }

    /// Eligible for solo live-copy: enabled **and** `copy_role ∈ {solo, both}`.
    /// `enabled` remains the master switch; role only chooses *how* we use
    /// an enabled wallet (see migration `0044` / leader-copy-role design).
    pub fn is_solo_eligible(&self) -> bool {
        self.enabled && matches!(self.copy_role.as_str(), "solo" | "both")
    }

    /// Eligible for cluster signal enter: enabled **and**
    /// `copy_role ∈ {cluster_signal, both}`.
    pub fn is_cluster_signal_eligible(&self) -> bool {
        self.enabled && matches!(self.copy_role.as_str(), "cluster_signal" | "both")
    }
}

/// One observed leader trade, shadow-logged for fill-quality measurement
/// (mirrors the `leader_trades` table, migration `0014`). Insert-time shape,
/// like [`NewOrder`] — the DB assigns `id`/`created_at`.
#[derive(Debug, Clone, Default)]
pub struct NewLeaderTrade {
    pub leader: String,
    pub token: String,
    pub side: String, // "buy" | "sell"
    pub actionable: bool,
    pub leader_price_weth: Option<f64>,
    pub leader_mc_weth: Option<f64>,
    /// Absolute WETH the leader spent (buy) or received from the swap (sell).
    /// Distinct from `leader_price_weth` (per-token). Migration `0019`.
    pub leader_size_weth: Option<f64>,
    /// Layer B.
    pub our_mark_price_weth: Option<f64>,
    /// Layer A (actionable candidates only).
    pub our_revm_price_weth: Option<f64>,
    /// Layer A.
    pub haircut_bps: Option<i32>,
    /// Layer B, vs `leader_price_weth`.
    pub slippage_bps: Option<f64>,
    pub latency_ms: Option<i64>,
    pub our_size_weth: Option<f64>,
    pub gas_weth: Option<f64>,
    pub position_id: Option<i64>,
    pub tx_hash: Option<String>,
    pub gate_reason: Option<String>,
    pub ws_arrival_ms: Option<i64>,
    pub ws_to_receipt_ms: Option<i64>,
    pub ws_to_classified_ms: Option<i64>,
    pub ws_to_decision_ms: Option<i64>,
    pub ws_to_sim_ms: Option<i64>,
    pub ws_to_position_ms: Option<i64>,
    pub ws_to_mark_ms: Option<i64>,
    /// Venue-agnostic route provenance (migration `0018`). `None` when the
    /// trade was never route-resolved at all (e.g. classified but dust-
    /// filtered before resolution ran).
    pub venue: Option<String>,
    pub resolve_source: Option<String>,
    pub route_confidence: Option<String>,
    /// The full resolved `RouteDescriptor` (migration `0018`'s `route_json`).
    /// Carries what the flat columns above can't — most importantly the V4
    /// `pool_key`, which is what decides whether a V4 route is evaluable at
    /// all. Added 2026-07-27: the column existed from `0018`, but
    /// `NewLeaderTrade` never had a field for it, so it was NULL on every row
    /// of every venue. That absence was misread as "the PoolKey never
    /// resolved" in `docs/BUGS.md` #7 — an empty `route_json` proved nothing,
    /// because it was empty unconditionally.
    pub route_json: Option<serde_json::Value>,
    /// The reconstructed executable path as a serialized
    /// `venues::route_plan::RoutePlanRecord` (migration `0031`), when one
    /// could be built. Distinct from `route_json`: that records which pool
    /// the token traded on, this records the ordered hops a live execution
    /// would actually submit, plus the evidence they were verified against.
    pub route_plan_json: Option<serde_json::Value>,
    /// A stable `plan_*` reason from `venues::route_plan::PlanRejection` when
    /// no executable path could be reconstructed; `None` when one could.
    pub route_plan_reason: Option<String>,
    /// B3 (2026-07-26 plan, migration `0028`): the leader's own token amount
    /// on this trade (human units, not wei — see `copytrade::watcher::wei_to_ether`),
    /// buy or sell. Feeds `Store::leader_token_balance`'s running tally, which
    /// `mirror_proportional`/`follow_leader` mirroring uses to size a
    /// `LeaderSell` as a fraction of the leader's remaining position instead
    /// of always mirroring 100%. `None` when the amount couldn't be computed
    /// (and for every row written before this migration).
    pub leader_token_amount: Option<f64>,
    // ── Plan 2 (migration `0032`) ─────────────────────────────────────────
    pub ws_to_plan_ms: Option<i64>,
    pub plan_to_sim_ms: Option<i64>,
    pub prefetch_duration_us: Option<i32>,
    pub evm_duration_us: Option<i32>,
    pub plan_sim_buy_ok: Option<bool>,
    pub plan_sim_sell_ok: Option<bool>,
    pub plan_sim_tokens_out: Option<String>,
    pub plan_sim_haircut_bps: Option<i32>,
    pub plan_sim_block: Option<i64>,
    pub plan_sim_duration_us: Option<i32>,
    pub plan_sim_reason: Option<String>,
    /// Launchpad surface columns (migration `0035`): leader call target,
    /// selector, unlocker address, and the full `ExecutionSurface` JSON for
    /// copy-funnel SQL without joining through other tables.
    pub leader_tx_to: Option<String>,
    pub leader_tx_selector: Option<String>,
    pub leader_unlocker: Option<String>,
    pub execution_surface_json: Option<serde_json::Value>,
    /// How we first saw this leader tx: `feed` | `alchemy` (migration `0039`).
    pub detect_source: Option<String>,
    /// Feed WS arrival → buy broadcast (not inclusion). Fast-path only
    /// (migration `0042`); `None` on receipt-based entries.
    pub ws_to_broadcast_ms: Option<i64>,
}

/// One page of `GET /control/leader-trades` — `items` is the current page
/// (newest-first), `total` is the full matching count for page controls.
#[derive(Debug, Clone, Serialize)]
pub struct LeaderTradesPage {
    pub items: Vec<LeaderTradeView>,
    pub total: i64,
}

/// Read-side view of one `leader_trades` row (dashboard "copied trades" view,
/// M4) — the leader's OWN observed fill next to whatever we did about it, so
/// an operator can see the leader's actual entry, not just our own resulting
/// position. `position_state` is `None` when this trade never opened a
/// position (dust/filtered, or a sell) or the position was since deleted;
/// joined in by `Store::list_leader_trades` for a one-request view.
#[derive(Debug, Clone, Serialize)]
pub struct LeaderTradeView {
    pub id: i64,
    pub leader: String,
    /// Current roster handle for `leader`, if still in `leaders`. Dashboard
    /// prefers this over the raw address; `None` when the wallet was removed
    /// from the roster (fall back to a short address).
    pub leader_handle: Option<String>,
    pub token: String,
    pub side: String,
    pub actionable: bool,
    pub leader_price_weth: Option<f64>,
    pub leader_mc_weth: Option<f64>,
    pub leader_size_weth: Option<f64>,
    pub our_mark_price_weth: Option<f64>,
    pub our_revm_price_weth: Option<f64>,
    pub haircut_bps: Option<i32>,
    pub slippage_bps: Option<f64>,
    pub our_size_weth: Option<f64>,
    pub position_id: Option<i64>,
    pub position_state: Option<String>,
    /// Wall-clock ms between our WS feed learning about this trade and the
    /// block that actually mined it — see `copytrade::watcher::latency_ms_since_block`.
    /// `None` for trades observed before this was wired up (2026-07-24) or
    /// where the block-timestamp fetch failed.
    pub latency_ms: Option<i64>,
    pub tx_hash: Option<String>,
    pub gate_reason: Option<String>,
    pub ws_arrival_ms: Option<i64>,
    pub ws_to_receipt_ms: Option<i64>,
    pub ws_to_classified_ms: Option<i64>,
    pub ws_to_decision_ms: Option<i64>,
    pub ws_to_sim_ms: Option<i64>,
    pub ws_to_position_ms: Option<i64>,
    pub ws_to_mark_ms: Option<i64>,
    /// A6 (2026-07-26 copytrade-paper-to-live plan): ws-arrival to
    /// `execute_buy` returning, i.e. sign + broadcast + receipt wait.
    /// `None` for paper entries (nothing is sent) and for trades that
    /// predate migration `0025`.
    pub ws_to_tx_sent_ms: Option<i64>,
    /// B2 (2026-07-26 plan, migration `0027`): set when this trade produced
    /// a confirm-mode proposal instead of (yet) a position.
    pub pending_entry_id: Option<i64>,
    pub created_at_unix: i64,
    pub venue: Option<String>,
    pub resolve_source: Option<String>,
    pub route_confidence: Option<String>,
    /// Best-effort ERC-20 `symbol()` (migration `0021`), joined in from
    /// `launches.token_symbol`. `None` for a token whose symbol was never
    /// resolved (revert, non-string return, or a launch row from before
    /// this migration) — the dashboard falls back to the short address.
    pub token_symbol: Option<String>,
}

/// One recorded change to a leader's config (migration `0030`). Exists so a
/// silent window in a leader's telemetry can be attributed: "we had them
/// disabled" and "we were watching and dropped their trades" look identical
/// from `leader_trades` alone but demand opposite responses.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct LeaderConfigEvent {
    pub at_unix: i64,
    pub address: String,
    pub handle: Option<String>,
    /// `added` | `updated` | `removed`.
    pub action: String,
    /// `enabled` as of just after this change; `None` when removed.
    pub enabled: Option<bool>,
    /// `{column: [before, after]}` on update; the whole row on add/remove.
    pub changed: serde_json::Value,
}

/// Insert-time shape for one `cluster_events` row (migration `0041`). The DB
/// assigns `id` / `created_at`. Every cluster signal that does not enter MUST
/// land here with `event_type = "skip"` and a concrete `skip_reason`.
#[derive(Debug, Clone, Default)]
pub struct NewClusterEvent {
    pub timestamp_ms: i64,
    pub token: String,
    pub leader_wallet: String,
    pub leader_handle: Option<String>,
    pub tx_hash: String,
    /// `trigger` | `confirm` | `skip` | `scout_entered` | `confirm_entered` | `expired`
    pub event_type: String,
    /// Set when `event_type = "skip"`; null otherwise.
    pub skip_reason: Option<String>,
    pub size_eth: Option<f64>,
    pub venue: Option<String>,
    pub ws_to_broadcast_ms: Option<i64>,
    pub block_lag: Option<i32>,
    pub cluster_window_id: Option<String>,
}

/// Optional filters for [`crate::store::Store::list_cluster_events`].
#[derive(Debug, Clone)]
pub struct ClusterEventFilter {
    pub token: Option<String>,
    pub leader_wallet: Option<String>,
    pub event_type: Option<String>,
    pub skip_reason: Option<String>,
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub limit: i64,
}

impl Default for ClusterEventFilter {
    fn default() -> Self {
        Self {
            token: None,
            leader_wallet: None,
            event_type: None,
            skip_reason: None,
            since_ms: None,
            until_ms: None,
            limit: 100,
        }
    }
}

/// Read shape for `cluster_events` (migration `0041`) — Cluster dashboard +
/// `GET /cluster-events`. Newest-first listing uses `created_at` / `timestamp_ms`.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ClusterEvent {
    pub id: i64,
    pub timestamp_ms: i64,
    pub token: String,
    pub leader_wallet: String,
    pub leader_handle: Option<String>,
    pub tx_hash: String,
    pub event_type: String,
    pub skip_reason: Option<String>,
    pub size_eth: Option<f64>,
    pub venue: Option<String>,
    pub ws_to_broadcast_ms: Option<i64>,
    pub block_lag: Option<i32>,
    pub cluster_window_id: Option<String>,
    pub created_at_unix: i64,
}

/// A V4 paper position — `execution::v4_paper`'s in-memory working copy,
/// still a distinct shape from [`Position`] for the reasons its module doc
/// comment gives (the honeypot re-sim, dual-balance check, and per-pool WS
/// feed genuinely don't generalize to V4 yet), but as of C0 (2026-07-26
/// plan, migration `0029`) it is persisted as a `positions` row with
/// `route_venue = 'v4'`, not in a second `v4_paper_positions` table —
/// `v4_paper_positions` is retired, folded into the one shared table so
/// exposure/PnL accounting sees this capital by default. `Store` translates
/// to/from this shape at the boundary (`open_v4_paper_position`,
/// `open_v4_paper_positions`); every other field this position needs on
/// `positions` (`mode`, `exit_policy`, `route_venue`, `fresh_capital_weth`)
/// is filled in by the store, not carried here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V4PaperPosition {
    pub id: i64,
    pub token_address: String,
    /// Hex `PoolId` (`keccak256(abi.encode(PoolKey))`) — the key itself is
    /// re-fetched from `v4_pools` (migration `0022`) when needed, not
    /// duplicated here.
    pub pool_id: String,
    /// Lowercase leader address that triggered this entry, if any. Backed
    /// by `positions.entry_leader`.
    pub leader: Option<String>,
    pub state: String, // "open" | "closed"
    pub entry_price_weth: f64,
    pub size_tokens: f64,
    pub size_weth_in: f64,
    pub weth_out: f64,
    pub peak_price_weth: Option<f64>,
    pub ladder_stage: i32,
    pub close_reason: Option<String>,
    pub opened_at_unix: i64,
}

/// The mutable fields of a position, updated together on every state transition
/// (persisted synchronously — spec §9). `closed_at` is stamped by the store
/// when `state` becomes `"closed"`.
#[derive(Debug, Clone)]
pub struct PositionUpdate {
    pub id: i64,
    pub state: String,
    pub size_tokens: f64,
    pub weth_out: f64,
    pub peak_price_weth: Option<f64>,
    pub ladder_stage: i32,
    pub close_reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venues::route_plan::{PlanHop, RoutePlan, RoutePlanRecord, NATIVE};
    use crate::venues::PoolKey;
    use alloy::primitives::{Address, B256};

    /// Reference CARCAT/native pool (same constants as `venues::route_plan` tests).
    const CARCAT: &str = "0xf12d7850fdfacb3aef433b96a76774a62353cccc";
    const REFERENCE_POOL_ID: &str =
        "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03";
    const HOOK: &str = "0x31200554eca1eff6d130dbec7975afa1234b60cc";

    fn sample_route_plan_record() -> RoutePlanRecord {
        let key = PoolKey {
            currency0: "0x0000000000000000000000000000000000000000".to_string(),
            currency1: CARCAT.to_string(),
            fee: 0,
            tick_spacing: 200,
            hooks: HOOK.to_string(),
        };
        let pool_id: B256 = REFERENCE_POOL_ID.parse().unwrap();
        let hop = PlanHop::v4(NATIVE, CARCAT.parse::<Address>().unwrap(), &key, pool_id)
            .expect("reference hop");
        let plan = RoutePlan::new(vec![hop]).expect("single-hop plan");
        RoutePlanRecord::new(plan, 20250727, B256::repeat_byte(0xab), Some(1_000))
    }

    #[test]
    fn position_route_plan_json_round_trips_plan_hash() {
        let record = sample_route_plan_record();
        let plan_hash = record.plan_hash;
        let pos = Position {
            id: 1,
            token_address: CARCAT.to_string(),
            mode: "live".into(),
            state: "open".into(),
            entry_price_weth: 1e-9,
            size_tokens: 100.0,
            size_weth_in: 0.01,
            weth_out: 0.0,
            peak_price_weth: Some(1e-9),
            ladder_stage: 0,
            close_reason: None,
            opened_at_unix: 0,
            exit_policy: "ladder".into(),
            personal_tp_mult: None,
            personal_tp_pct: None,
            route_venue: "v4".into(),
            max_hold_secs: None,
            stop_loss_enabled: true,
            fresh_capital_weth: 0.01,
            pool_id: Some(REFERENCE_POOL_ID.to_string()),
            route_plan_json: Some(serde_json::to_value(&record).unwrap()),
        };

        let encoded = serde_json::to_value(&pos).expect("serialize Position");
        let decoded: Position = serde_json::from_value(encoded).expect("deserialize Position");
        assert_eq!(decoded.route_venue, "v4");
        let round_tripped: RoutePlanRecord = serde_json::from_value(
            decoded
                .route_plan_json
                .expect("route_plan_json must survive round-trip"),
        )
        .expect("deserialize RoutePlanRecord from position JSON");
        assert_eq!(round_tripped.plan_hash, plan_hash);
    }

    fn leader_with_role(enabled: bool, copy_role: &str) -> LeaderConfig {
        LeaderConfig {
            address: "0x7a2363a401b2340c7941dd2eeff0196a5078d2e6".into(),
            handle: "test".into(),
            enabled,
            size_weth: 0.01,
            mc_floor_weth: None,
            mc_ceiling_weth: None,
            min_buy_weth: 0.0,
            exit_mode: "mirror".into(),
            copy_gate_enabled: true,
            max_revm_price_gap_bps: 2_500,
            max_haircut_bps: 350,
            prevent_reentry: false,
            personal_tp_mult: 2.0,
            personal_tp_pct: 50,
            max_hold_secs: None,
            stop_loss_enabled: true,
            copy_role: copy_role.into(),
        }
    }

    #[test]
    fn copy_role_helpers_require_enabled_and_match_role() {
        assert!(leader_with_role(true, "solo").is_solo_eligible());
        assert!(!leader_with_role(true, "solo").is_cluster_signal_eligible());

        assert!(!leader_with_role(true, "cluster_signal").is_solo_eligible());
        assert!(leader_with_role(true, "cluster_signal").is_cluster_signal_eligible());

        assert!(leader_with_role(true, "both").is_solo_eligible());
        assert!(leader_with_role(true, "both").is_cluster_signal_eligible());

        // enabled is the master switch — disabled never eligible for either path.
        assert!(!leader_with_role(false, "solo").is_solo_eligible());
        assert!(!leader_with_role(false, "cluster_signal").is_cluster_signal_eligible());
        assert!(!leader_with_role(false, "both").is_solo_eligible());
        assert!(!leader_with_role(false, "both").is_cluster_signal_eligible());
    }

    #[test]
    fn copy_role_defaults_to_solo_on_deserialize() {
        let v = serde_json::json!({
            "address": "0x7a2363a401b2340c7941dd2eeff0196a5078d2e6",
            "handle": "test",
            "enabled": true,
            "size_weth": 0.01,
            "mc_floor_weth": null,
            "mc_ceiling_weth": null,
            "min_buy_weth": 0.0,
            "exit_mode": "mirror"
        });
        let cfg: LeaderConfig = serde_json::from_value(v).expect("deserialize");
        assert_eq!(cfg.copy_role, "solo");
        assert!(cfg.is_solo_eligible());
        assert!(!cfg.is_cluster_signal_eligible());
    }
}
