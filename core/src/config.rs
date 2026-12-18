use anyhow::Result;
use serde::{Deserialize, Deserializer};

#[derive(Clone, Deserialize)]
pub struct Config {
    pub database_url: String,
    pub alchemy_ws: String,
    pub alchemy_rpc: String,
    pub sequencer_feed_ws: String,
    /// HTTP endpoint for `eth_sendRawTransaction` / Sync only (reads stay on
    /// Alchemy via [`crate::execution::pick_rpc`]). Empty falls back to the
    /// read RPC.
    #[serde(default = "d_sequencer_rpc")]
    pub sequencer_rpc: String,
    /// Skip live `estimateGas` on buy/sell happy path; use this fixed limit
    /// (above the 2026-07-29 OOG postmortem). `0` restores estimate+pad.
    #[serde(default = "d_copy_fixed_gas_limit", deserialize_with = "de_u128")]
    pub copy_fixed_gas_limit: u128,
    pub public_rpc: String,
    pub server_bind: String, // e.g. "127.0.0.1:8080"

    #[serde(default = "d_max_haircut_bps")]
    pub max_haircut_bps: u64,
    // NOTE: `envy` (built on serde treating every env var as a string) cannot
    // deserialize u128/i128 — its deserializer answers `deserialize_u128` with
    // "u128 is not supported". Without `deserialize_with`, merely SETTING
    // `MIN_LIQ_WEI` / `SCOUT_SIZE_WEI` crashes startup, and the defaults only work
    // because the `default` fn bypasses string parsing. `de_u128` parses the
    // string ourselves so these are actually tunable from the environment.
    // Recalibrated 2 WETH -> 0.25 WETH after live validation (2026-07-12)
    // proved pools on this chain launch with the initial LP mint entirely
    // one-sided (all meme token, zero WETH) and accumulate WETH purely
    // through organic buy-swaps afterward — there's no seeded-liquidity
    // amount to calibrate against, just "how much real buy interest has
    // shown up so far". 0.25 WETH is ~12x `scout_size_wei` (keeps our own
    // probe buy's price impact reasonable) without demanding so much volume
    // that we miss early-momentum tokens. This is no longer a same-instant
    // gate check — see `safety::GateOutcome::Pending` / `watcher` — a launch
    // below this floor is watched, not rejected outright.
    #[serde(default = "d_min_liq_wei", deserialize_with = "de_u128")]
    pub min_liq_wei: u128,
    // How long to watch a `Pending` launch's live swaps for `min_liq_wei` to
    // be crossed before giving up and finalizing it as rejected. 15 minutes:
    // long enough for a genuinely-catching-on token to show initial buy
    // pressure, short enough not to tie up a swap subscription forever on
    // launches nobody ever buys.
    #[serde(default = "d_liquidity_watch_ttl_secs")]
    pub liquidity_watch_ttl_secs: u64,
    // Hard-reject floor only. This does NOT need to be high: it exists to catch
    // pools that hold only a sliver of total supply (any holder can nuke the
    // pool), not to demand "most" of supply be in-pool. That broader
    // distribution risk (e.g. 25-70% in-pool) is a *scoring* penalty, not a
    // gate rejection — see `scoring::score_token`'s distribution term.
    // Recalibrated from 60 -> 25 after live validation against Robinhood Chain
    // (2026-07-12): two real, sellable (198bps), non-honeypot tokens sourced
    // from X sat at 43-45% in-pool and were being hard-rejected by the old
    // 60% floor, which would have silently dropped legitimate candidates.
    //
    // IMPORTANT — checked against the *launch-time* allocation, not a live
    // read: on this chain `pool_supply_pct` only ever decreases after launch
    // (buys pull tokens out of the pool), so comparing a live read against
    // this floor would eventually false-reject any token that gets bought a
    // lot — the opposite of what the floor is for. `pipeline::run_gate`
    // captures the value once at (effectively) launch time and pins it
    // through any re-gate; see its `pinned_supply_pct` doc comment. With
    // launch-time semantics this floor is really an "insider pre-allocation"
    // filter: normal launches here mint ~100% of supply into the pool, so
    // anything below 25% means the team deliberately withheld the vast
    // majority of supply before anyone could buy.
    #[serde(default = "d_min_pool_supply_pct")]
    pub min_pool_supply_pct: u8,
    #[serde(default = "d_scout_size_wei", deserialize_with = "de_u128")]
    pub scout_size_wei: u128, // simulation buy size (~$60)

    // Outcome-tracker batch cap per 60s tick. The tracker used to evaluate
    // *every* due token sequentially each tick; with a growing backlog and no
    // per-token timeout, one hung RPC read stalled the whole tick and the
    // backlog never drained. The batch is now bounded (newest-first, with a
    // small reserve for the oldest so the backlog still drains — see
    // `Store::launches_due_for_outcome`).
    #[serde(default = "d_outcome_batch_max")]
    pub outcome_batch_max: i64,
    // Hard wall-clock cap per token evaluation. `evaluate_token` does two
    // sequential RPC round-trips (a `balanceOf` + a revm re-sim) with no
    // internal timeout, so a *hung* (not errored) connection would otherwise
    // block a tracker slot indefinitely. On elapse the token is left due and
    // retried next tick, exactly like a transient error.
    #[serde(default = "d_outcome_eval_timeout_secs")]
    pub outcome_eval_timeout_secs: u64,
    // Poison-pill give-up threshold (migration `0008`). After this many
    // *consecutive* eval failures (timeout or transient error; reset to 0 by any
    // success) the tracker stops re-selecting a token — see
    // `Store::launches_due_for_outcome`. Default is deliberately generous: a
    // token that failed this many ticks in a row (each already throttled to the
    // 10-minute re-check interval) is a genuine bad contract, not a transient
    // blip. Set to a very large number to disable give-up (throttling stays).
    #[serde(default = "d_outcome_max_eval_failures")]
    pub outcome_max_eval_failures: i32,
    // Master switch for the analytics outcome tracker (`outcomes::run_tracker`).
    // The tracker only OBSERVES chain state to build the Phase-2 tuning dataset —
    // it is NOT part of live trading or the safety gate. Its periodic revm
    // re-sims are the dominant *discretionary* RPC/CU consumer during quiet
    // periods, so this flag lets it be paused (e.g. overnight cost control)
    // without touching any trade path. Default `true` (collect analytics).
    #[serde(default = "d_outcome_tracker_enabled")]
    pub outcome_tracker_enabled: bool,

    // ---- Execution phase (Milestone 0, exits-first plan) --------------------
    // Everything below is the trading layer's config. All env-tunable; the
    // spec defaults are *starting guesses* — the forward paper burn-in is what
    // actually tunes them (see the plan's M4 milestone gate). The FIRST live
    // run must override sizes downward via env, not by editing these.
    //
    // Boot-time default execution mode: 'paper' | 'confirm' | 'auto'. This only
    // SEEDS the persistent `control` row the first time; after that the DB value
    // (mutated at runtime via `POST /control/mode`) wins. Kill switch overrides
    // every mode. See `control::ControlState`.
    #[serde(default = "d_exec_mode")]
    pub exec_mode: String,
    // Scout (first, probing) entry size. Mirrors `scout_size_wei`'s default so
    // the probe buy and the sim buy are the same size unless deliberately split.
    #[serde(default = "d_scout_entry_wei", deserialize_with = "de_u128")]
    pub scout_entry_wei: u128,
    // Follow-on "confirmation" add placed on a scout that keeps looking good.
    #[serde(default = "d_confirm_add_wei", deserialize_with = "de_u128")]
    pub confirm_add_wei: u128,
    // Exposure limits (enforced at entry in M4; carried here from M0 so the
    // schema/config are stable before the entry engine reads them).
    #[serde(default = "d_max_concurrent_positions")]
    pub max_concurrent_positions: u32,
    #[serde(default = "d_max_total_at_risk_wei", deserialize_with = "de_u128")]
    pub max_total_at_risk_wei: u128,
    #[serde(default = "d_per_token_max_wei", deserialize_with = "de_u128")]
    pub per_token_max_wei: u128,
    #[serde(default = "d_daily_loss_breaker_wei", deserialize_with = "de_u128")]
    pub daily_loss_breaker_wei: u128,
    // Exit engine (spec §7). TP ladder: sell `tp_sell_pct` at `tp1_mult`, again
    // at `tp2_mult`; trail by `trailing_drawdown_pct` once past tp1; hard stop
    // at `stop_loss_pct` below entry; force exit at `max_hold_secs`.
    #[serde(default = "d_tp1_mult")]
    pub tp1_mult: f64,
    #[serde(default = "d_tp2_mult")]
    pub tp2_mult: f64,
    #[serde(default = "d_tp_sell_pct")]
    pub tp_sell_pct: u8,
    #[serde(default = "d_trailing_drawdown_pct")]
    pub trailing_drawdown_pct: u8,
    #[serde(default = "d_stop_loss_pct")]
    pub stop_loss_pct: u8,
    #[serde(default = "d_max_hold_secs")]
    pub max_hold_secs: u64,
    // TP1-continuation add: once, right when `ladder_stage` first reaches 1
    // (the TP1 rung just sold), optionally reinvest a fraction of THAT rung's
    // own realized WETH back into the position. DISABLED BY DEFAULT (0.0).
    //
    // Motivated by the live-only trade history (n=338, see the "TP1-add"
    // discussion this was scoped from): positions that ever hit TP1 almost
    // never die to a rug afterward (91-92% of post-TP1 closes are `trailing`,
    // only ~5% are `rug_liquidity`/`rug_sim`), and 42.8% of TP1-hitters (59
    // of 138) went on to also clear TP2, averaging a 4.5x peak. TP1 is a real
    // continuation signal here, not noise — but this has NOT been piloted
    // yet, so it ships inert like every other unvalidated candidate in this
    // codebase. Deliberately self-funded (sized off the TP1 rung's own
    // proceeds, not fresh capital) so enabling this can never push total
    // capital at risk above what the position already had before TP1 —
    // worst case it gives back today's realized profit on that one rung.
    #[serde(default = "d_tp1_add_reinvest_pct")]
    pub tp1_add_reinvest_pct: f64,
    // Skip the TP1-continuation add if price has already run past this
    // multiple of entry — too little room left before TP2 sells the added
    // tranche right back out for a compressed (or negative) return on that
    // chunk specifically. Default 2.7 sits at the 70%-of-the-way point
    // between the default tp1_mult (2.0) and tp2_mult (3.0); inert while
    // `tp1_add_reinvest_pct` is 0.0.
    #[serde(default = "d_tp1_add_max_entry_mult")]
    pub tp1_add_max_entry_mult: f64,
    // How often the *expensive* honeypot re-sim (`simulate_round_trip`) runs
    // while a LIVE position is held. The cheap dual-balance liquidity-pull check
    // still runs every `RUG_CHECK_INTERVAL` (3s); only the storage-heavy sell
    // re-simulation is throttled to this cadence. It exists to catch a token
    // that *turns into* a honeypot mid-hold (sells disabled after entry) — a
    // slow-changing condition, so 30s is plenty. Running it every 3s per
    // position (paper included) was ~90% of the Alchemy CU bill; a true honeypot
    // flip is un-exitable either way, so a slightly later detection is
    // PnL-neutral and the stop-loss (real-time price) bounds any false positive.
    #[serde(default = "d_rug_resim_interval_secs")]
    pub rug_resim_interval_secs: u64,
    // Escalating slippage tolerance for exit orders: try the first, then widen
    // to the next on failure (a rug in progress justifies eating more slippage
    // to get out). Comma-separated in the env (envy splits on ',').
    #[serde(default = "d_exit_slippage_ladder_bps")]
    pub exit_slippage_ladder_bps: Vec<u64>,
    // Blocks a submitted tx may sit unconfirmed before it's replaced with a
    // higher tip (M3). At ~100ms blocks, 20 blocks ≈ 2s.
    #[serde(default = "d_stuck_blocks")]
    pub stuck_blocks: u64,

    // ---- Paper burn-in auto-entry (interim, pre-M4) -------------------------
    // A crude, config-gated auto-entry so the exit machinery gets real practice
    // on live launches without hand-curling `POST /control/paper-enter` for each
    // one. NOT the real entry engine (that's M4, with funding-diversity/staleness
    // triggers + exposure math) — this only fires in *paper* mode, opens ONE
    // paper scout per qualifying launch, and exists purely to feed the M1 exit
    // burn-in. Off by default; `max_concurrent_positions` still caps it.
    #[serde(default = "d_paper_auto_entry")]
    pub paper_auto_entry: bool,
    // Minimum checkpoint score to auto-enter. Recalibrated 2026-07-12 from 70 to 55
    // after production score-vs-outcome analysis showed the 55-64 band matched or
    // beat >=70 on win rate, avg P&L, and rug rate (see docs/STATUS.md). Tunable per
    // burn-in.
    #[serde(default = "d_paper_auto_min_score")]
    pub paper_auto_min_score: i32,

    // ---- Entry engine (Milestone 4) -----------------------------------------
    // Staleness tail-guards for the scout entry trigger (`execution::entry`).
    // These are deliberately loose — the entry *signal* is the score threshold
    // (`paper_auto_min_score`); these only veto pathological entries. See the
    // plan's "Amendments" decision record (2026-07-12) for why the price cap is
    // 10x, not the spec's original 4x (the burn-in's >4x bucket outperformed, so
    // 4x would have deleted real profit).
    //
    // Reject entries whose price has already run past this multiple of the
    // launch-price baseline. Skipped when the launch has no baseline.
    #[serde(default = "d_entry_max_multiple")]
    pub entry_max_multiple: f64,
    // Reject entries on launches older than this (seconds). Redundant in normal
    // operation (the scoring window ends at 300s); insurance against a delayed
    // checkpoint landing late.
    #[serde(default = "d_entry_max_age_secs")]
    pub entry_max_age_secs: u64,
    // Reject entries on launches whose buyer velocity at the entry checkpoint
    // exceeds this many buyers/min. DISABLED BY DEFAULT (0.0) — see below.
    //
    // Originally added 2026-07-14 from our own 221-trade sample, where the
    // unsellable/honeypot bucket averaged ~140 buyers/min vs ~60 for trailing
    // winners — looked like a clean bundled-bot tell. A same-day full-universe
    // forensic pass (8,087 labeled outcome, not just our trades) OVERTURNED
    // this: tokens that eventually `ran` exceeded 120bpm 36.2% of the time,
    // vs only 3.5-4.4% for `rugged`/`died`. At full-population scale, high
    // early buyer velocity is a feature of real winners, not a honeypot
    // signature — the small-sample result was an artifact of our own entry
    // gate already conditioning the sample on `score >= 55`. Left at 0.0
    // (disabled) until a methodology that doesn't suffer this selection bias
    // validates a velocity-based guard. The mechanism stays wired (see
    // `entry::decide_entry`) for that future validation; `0.0` here means it
    // never fires.
    #[serde(default = "d_entry_max_buyers_per_min")]
    pub entry_max_buyers_per_min: f64,
    // Reject entries whose market cap at the entry checkpoint (`entry_price_weth
    // * launches.total_supply`) is below this WETH floor. DISABLED BY DEFAULT
    // (0.0) — see `docs/EDGE-ANALYSIS.md` §13: a full-history reconstruction of
    // our own 626 closed positions found `<5k`-USD-equivalent entries (~2.7 WETH
    // at the implied rate used there) net -0.566 WETH / 144 trades (20.8% win
    // rate) against +0.92 WETH net for everything else (`>=20k`: 55.4% win
    // rate), p~9e-12 on the win-rate gap — driven by rug concentration at that
    // size, not by score (score has zero MC-related terms, near-zero measured
    // correlation with MC in that same data). Strong single-window evidence,
    // not yet cross-validated on a second window — paper-pilot before trusting
    // it live. Mechanism stays wired the same way `entry_max_buyers_per_min`
    // is: `0.0` never fires. WETH-denominated deliberately, not USD — this
    // chain's WETH has no on-chain USD oracle (see `chain::token_total_supply`'s
    // doc comment), so gating in USD terms would require re-introducing the
    // implied-rate workaround §13 used only for offline analysis.
    #[serde(default = "d_entry_min_mc_weth")]
    pub entry_min_mc_weth: f64,

    // ---- Executor (Milestone 3) ---------------------------------------------
    // Hot-wallet private key (0x-prefixed hex, 32 bytes). NEVER committed; on
    // AWS it comes from SSM Parameter Store into the container env. Empty
    // string (default) means no live send path — every live-mode action errors
    // loudly rather than silently no-op'ing.
    #[serde(default)]
    pub hot_wallet_key: String,
    // Deployed RadarSwapper address. Empty until `deploy_swapper` has run.
    #[serde(default)]
    pub swapper_address: String,
    // Deployed RadarSwapperV2 address (2026-07-30 V2 Live Executor). Empty
    // until `deploy_swapper_v2` has run. Deployed ahead of flipping
    // `copy_allow_v2`, so going live later is an admin-dashboard toggle
    // against an address that already exists.
    #[serde(default)]
    pub swapper_v2_address: String,
    // Deployed RadarSwapperV4 address (2026-07-26 plan Phase 2). Empty until
    // `deploy_swapper_v4` has run. Deployed ahead of the live V4 execution
    // path being wired, so going live later is `COPY_ALLOW_V4` +
    // `LIVE`/`EXEC_MODE` toggles against an address that already exists,
    // not a fresh deploy under time pressure.
    #[serde(default)]
    pub swapper_v4_address: String,
    // Chain id for signing (Robinhood Chain = 4663). Verified via chain_probe.
    #[serde(default = "d_chain_id")]
    pub chain_id: u64,
    // Max slippage tolerated on a live BUY, in bps, converted to a min-out
    // core-side. SELLS no longer use this — they walk `exit_slippage_ladder_bps`
    // (escalating per `Slippage()` revert) instead, so a genuine rug can always
    // dump out at the widest rung while a normal buy stays bounded here.
    #[serde(default = "d_max_slippage_bps")]
    pub max_slippage_bps: u64,
    // Boot-reconciliation tolerance (bps) between a live position's recorded
    // token size and the swapper's actual on-chain balance. A normal
    // fee-on-transfer / tax token lands slightly fewer tokens than the buy's
    // pre-send estimate recorded, so too tight a tolerance (the original flat
    // 1%) misclassifies a healthy taxed position as `MissingBalance` and
    // force-closes it recording a 100% loss. 500 bps (5%) comfortably absorbs
    // normal transfer taxes while still catching a real "sold out from under
    // us" (tokens ~gone, not 5% off). Env-tunable per token class.
    #[serde(default = "d_recon_tolerance_bps")]
    pub recon_tolerance_bps: u64,

    // ---- Strategy select (copytrade pivot, 2026-07-23) ----------------------
    // Which entry head drives the pipeline: 'scanner' (legacy PoolCreated ->
    // gate -> score -> decide_entry) or 'copytrade' (leader_watcher ->
    // resolve_launch -> copy_enter). Both share the same exit engine/executor/
    // store/dashboard — this only swaps how positions get opened. See
    // docs/superpowers/plans/2026-07-23-copytrade-follower.md. Parsed
    // fail-loud in `main.rs` (typo in STRATEGY should not silently boot the
    // wrong entry head), mirroring `ExecMode::parse`.
    #[serde(default = "d_strategy")]
    pub strategy: String,
    // Heartbeat staleness threshold for `leader_watcher`'s `HealthProbe`, in
    // seconds. Unlike `INGESTION_STALENESS` (a hardcoded const — PoolCreated
    // fires constantly so its cadence never needs tuning), leader-trade
    // volume varies a lot per roster, so this stays env-tunable. Must
    // comfortably exceed the WS keepalive/poll tick `leader_watcher` beats on
    // (NOT the sparse leader-trade cadence itself — see copytrade::watcher's
    // doc comment), the same "beat interval -> ~3x threshold" sizing
    // `supervise::spawn_supervised`'s doc comment recommends.
    #[serde(default = "d_leader_ws_staleness_secs")]
    pub leader_ws_staleness_secs: u64,
    // Boot-time seed for the `leaders` table (migration `0014`) — SEEDS ONLY
    // (like `EXEC_MODE` seeds `control`): after first boot the DB/dashboard
    // is authoritative and this is never re-applied over an operator edit
    // (see `Store::seed_leaders`'s `ON CONFLICT DO NOTHING`). Grammar, one
    // leader per `;`-separated entry, `:`-separated fields within an entry:
    //   address:handle:size_weth:mc_floor_weth:mc_ceiling_weth:min_buy_weth:exit_mode
    // `mc_floor_weth`/`mc_ceiling_weth` may be empty (no bound).
    // `exit_mode` is `mirror` or `backstop_only`. WETH-, not USD-,
    // denominated throughout — this chain has no on-chain USD oracle (see
    // migration `0014`'s doc comment) — so the plan's human-readable
    // "$30 min buy" / "$5-200K MC band" figures are approximated here in
    // WETH at a rough ~$1850/WETH implied rate (the same rate
    // `entry_min_mc_weth`'s doc comment derives from `EDGE-ANALYSIS.md`
    // §13's own USD-equivalent reconstruction), NOT a live oracle read —
    // tune via this env var if that rate drifts. Defaults to the locked v1
    // roster (docs/superpowers/plans/2026-07-23-copytrade-follower.md
    // "Roster (v1)" + "Locked decisions" #2/#3): HunterOnlyETH (trench, no MC
    // floor, ~$150K soft ceiling, full 0.0075 WETH size) and Reljoo (mid-MC,
    // ~$15K-equiv (~17.5 WETH... see below) floor, no ceiling, sized down
    // 3x per the plan's "Reljoo caveat").
    #[serde(default = "d_copy_leaders")]
    pub copy_leaders: String,
    // Optional pre-buy honeypot sim even when copying (cheap insurance on
    // top of the leader's own apparent conviction) — config toggle per the
    // plan's "Config additions" note. `copy_enter` doesn't call this in M1
    // (paper mode already gets its sellability answer for free from
    // `simulate_paper_buy`'s own round-trip sim); wired for M3's live path.
    #[serde(default = "d_copy_safety_gate")]
    pub copy_safety_gate: bool,
    // B4 (2026-07-26 copytrade-paper-to-live plan): ceiling on FRESH capital
    // a leader's repeat-buys can add to one copytrade position, as a
    // multiple of that leader's own `size_weth`. "Fresh" excludes TP1-
    // continuation adds (`tp1_add_reinvest_pct`), which are self-funded from
    // realized profit and therefore exempt — see `Position::fresh_capital_weth`'s
    // doc comment. 3x lets a leader's real conviction plays (the ~37% of
    // tokens with 2+ leader buys, per the plan's buy-tx-count table) scale in
    // meaningfully without an unbounded position size; it does not cap the
    // position's total value, which can still grow past this through gains.
    #[serde(default = "d_scale_in_max_mult")]
    pub scale_in_max_mult: f64,
    // Whether an actionable candidate gets the full Layer A revm round-trip
    // sim (`copytrade::shadow::layer_a_sim`) or just Layer B's cheap mark
    // read. Default on; off drops Layer A CU to near-zero for a "just watch
    // latency" mode.
    #[serde(default = "d_copy_shadow_revm")]
    pub copy_shadow_revm: bool,

    // ---- Venue-agnostic route resolution (2026-07-24 plan) -------------------
    // Extra Uniswap V3 factory addresses (comma-separated hex, beyond
    // `detector::V3_FACTORY`) to include in the Tier-3 diagnostic
    // `getPool` fallback scan — see `copytrade::resolve::resolve_route`'s
    // tier list. Empty by default (this chain's only known V3 factory is
    // the hardcoded one); set this if a second V3 deployment is
    // discovered/verified (e.g. via a `venue_probe`-style manual check)
    // before the receipt-derived Tier 2 path alone would find it.
    #[serde(default)]
    pub copy_extra_v3_factories: String,
    // Master switch for the Tier-3 brute-force factory/fee-tier scan
    // fallback. Default ON (matches this codebase's pre-existing
    // behavior) since Tier 2 (receipt-derived) is new and not yet proven
    // to cover every real route on this chain — flip off once telemetry
    // shows Tier 3 is never actually reached (`resolve_source =
    // 'factory_scan'` never appears in `leader_trades`/`venue_registry`).
    #[serde(default = "d_copy_allow_factory_scan_fallback")]
    pub copy_allow_factory_scan_fallback: bool,
    // The one V4 constant this codebase hardcodes/configures (2026-07-26
    // plan's explicit scope note: no pool address, PoolId, or token — just
    // this singleton). Empty by default, meaning V4 confidence promotion
    // and PoolKey resolution both stay off until set. Lowercased at use
    // sites, not here, to keep this struct a plain env mirror.
    #[serde(default)]
    pub v4_pool_manager: String,

    // ---- Admin API auth --------------------------------------------------
    // Bearer token guarding every `/control/*` route + `/wallet/balance`
    // (see `server::require_admin_token`). Empty string (default) means the
    // control API is UNAUTHENTICATED — matches this project's existing
    // "empty = disabled" convention (`hot_wallet_key`), but unlike that field
    // this one fails OPEN, not closed, so `main.rs` logs a loud warning at
    // boot when it's unset rather than silently trusting an empty string.
    // Never logged/printed — see the hand-rolled `Debug` impl below.
    //
    // `rename` is required: `envy` maps a field to its env var by upper-
    // casing the field's (serde) name verbatim, so an un-renamed
    // `admin_token` would read `ADMIN_TOKEN`, not `RADAR_ADMIN_TOKEN` — every
    // other field here happens to have no such prefix mismatch, which is
    // exactly what let this slip through review undetected until a live
    // boot smoke test caught it (`/control` returned 200 with zero
    // Authorization header even with the env var set).
    #[serde(default, rename = "radar_admin_token")]
    pub admin_token: String,

    /// Optional GMGN OpenAPI key for dashboard token-symbol fallback when
    /// on-chain `symbol()` misses. Same key `gmgn-cli` reads from
    /// `~/.config/gmgn/.env` (`GMGN_API_KEY`). Empty (default) = on-chain
    /// only. Never logged — see the hand-rolled `Debug` impl below.
    #[serde(default)]
    pub gmgn_api_key: String,

    // ---- Float autorebalancing (2026-07-30) ---------------------------------
    // The master on/off switch lives on `control` (`control::ControlState::
    // float_rebalance_enabled`, `/control/float-rebalance`), NOT here —
    // dashboard-toggleable at runtime like `copy_allow_v2`/`copy_allow_v4`,
    // rather than an env var that needs a restart. Off by default (migration
    // `0038`). These remaining fields (`FLOAT_MIN_*`/`FLOAT_TARGET_*` +
    // cadence) stay env-tunable — they're sizing knobs an operator sets once
    // per deployment, not something to flip live.
    //
    // Below this, V2's WETH float is topped back up to `float_target_v2_eth`.
    // `0.0` (default) means "never" (`rebalance::decide` skips a venue whose
    // min is <= 0), so leaving one venue's floor unset doesn't accidentally
    // start moving funds for it.
    #[serde(default)]
    pub float_min_v2_eth: f64,
    #[serde(default)]
    pub float_target_v2_eth: f64,
    #[serde(default)]
    pub float_min_v3_eth: f64,
    #[serde(default)]
    pub float_target_v3_eth: f64,
    #[serde(default)]
    pub float_min_v4_eth: f64,
    #[serde(default)]
    pub float_target_v4_eth: f64,
    // Periodic tick cadence for the autorebalancer's `supervise::spawn_supervised`
    // loop. Float drains slowly relative to any single trade, so this can be
    // coarse; 60s catches drift without adding meaningful RPC load.
    #[serde(default = "d_float_rebalance_interval_secs")]
    pub float_rebalance_interval_secs: u64,
    // Minimum time between two moves on the same (from, to) pair, so a single
    // busy venue can't trigger a rapid-fire top-up loop (e.g. a flaky balance
    // read racing the periodic tick and the post-skip reactive trigger).
    #[serde(default = "d_float_rebalance_cooldown_secs")]
    pub float_rebalance_cooldown_secs: u64,
}

/// Parse a u128 from an env var string. Needed because envy's serde
/// deserializer does not support u128 natively (see field note above).
fn de_u128<'de, D>(d: D) -> Result<u128, D::Error>
where
    D: Deserializer<'de>,
{
    let s = String::deserialize(d)?;
    s.trim().parse::<u128>().map_err(serde::de::Error::custom)
}

fn d_max_haircut_bps() -> u64 {
    350
}
fn d_min_liq_wei() -> u128 {
    250_000_000_000_000_000
} // 0.25 WETH
fn d_liquidity_watch_ttl_secs() -> u64 {
    900
} // 15 minutes
fn d_min_pool_supply_pct() -> u8 {
    25
}
fn d_scout_size_wei() -> u128 {
    20_000_000_000_000_000
} // 0.02 WETH
fn d_outcome_batch_max() -> i64 {
    20
}
fn d_outcome_eval_timeout_secs() -> u64 {
    10
}
fn d_outcome_max_eval_failures() -> i32 {
    8
}
fn d_outcome_tracker_enabled() -> bool {
    true
}
fn d_float_rebalance_interval_secs() -> u64 {
    60
}
fn d_float_rebalance_cooldown_secs() -> u64 {
    300
} // 5 minutes

fn d_exec_mode() -> String {
    "paper".to_string()
}
fn d_scout_entry_wei() -> u128 {
    20_000_000_000_000_000
} // 0.02 WETH (== scout_size_wei)
fn d_confirm_add_wei() -> u128 {
    20_000_000_000_000_000
} // 0.02 WETH
fn d_max_concurrent_positions() -> u32 {
    4
}
fn d_max_total_at_risk_wei() -> u128 {
    500_000_000_000_000_000
} // 0.5 WETH
fn d_per_token_max_wei() -> u128 {
    100_000_000_000_000_000
} // 0.1 WETH
fn d_daily_loss_breaker_wei() -> u128 {
    200_000_000_000_000_000
} // 0.2 WETH
fn d_tp1_mult() -> f64 {
    2.0
}
fn d_tp2_mult() -> f64 {
    3.0
}
fn d_tp_sell_pct() -> u8 {
    25
}
fn d_trailing_drawdown_pct() -> u8 {
    25
}
fn d_stop_loss_pct() -> u8 {
    40
}
fn d_max_hold_secs() -> u64 {
    21_600
} // 6h
fn d_tp1_add_reinvest_pct() -> f64 {
    0.0
} // disabled — see field doc comment
fn d_tp1_add_max_entry_mult() -> f64 {
    2.7
}
fn d_rug_resim_interval_secs() -> u64 {
    30
} // honeypot re-sim cadence (live only)
  // Ascending rungs, tried in order on a sell; each `Slippage()` revert widens
  // to the next. The final 10000-bps rung means "min-out 0 — accept ANY output,
  // including ~zero": the dump-to-exit give-up rung that lets a genuinely rugged
  // position (a drained pool whose stale mark still implies a large expected
  // payout) actually close instead of reverting forever. Only ever reached after
  // the tighter rungs have already failed, so a healthy sell never dumps at 0.
fn d_exit_slippage_ladder_bps() -> Vec<u64> {
    vec![300, 1000, 2500, 10000]
}
fn d_stuck_blocks() -> u64 {
    20
}
fn d_sequencer_rpc() -> String {
    "https://sequencer.mainnet.chain.robinhood.com".to_string()
}
fn d_copy_fixed_gas_limit() -> u128 {
    800_000
}
fn d_paper_auto_entry() -> bool {
    false
}
fn d_paper_auto_min_score() -> i32 {
    55
}
fn d_entry_max_multiple() -> f64 {
    10.0
}
fn d_entry_max_age_secs() -> u64 {
    600
} // 10 min
  // Disabled by default — see the field doc comment; the 2026-07-14 full-universe
  // forensic pass overturned the small-sample premise this cap was built on.
fn d_entry_max_buyers_per_min() -> f64 {
    0.0
}
// Disabled by default — see the field doc comment; paper-pilot before
// enabling (docs/EDGE-ANALYSIS.md §13 is one window, not yet cross-validated).
fn d_entry_min_mc_weth() -> f64 {
    0.0
}

fn d_strategy() -> String {
    "copytrade".to_string()
}
fn d_leader_ws_staleness_secs() -> u64 {
    150
} // ~30s WS keepalive tick x5
  // Locked v1 roster (see `Config::copy_leaders`'s doc comment for the
  // grammar + the USD->WETH approximation note): HunterOnlyETH (no MC floor,
  // ~$150K/~81 WETH soft ceiling, full 0.0075 WETH size) and Reljoo (~$17.5K/
  // ~9.5 WETH soft floor, no ceiling, 0.0025 WETH — sized down 3x per the
  // plan's "Reljoo caveat"). Both: ~$30/0.016 WETH min buy, `mirror` exit mode.
fn d_copy_leaders() -> String {
    "0x7a2363a401b2340c7941dd2eeff0196a5078d2e6:HunterOnlyETH:0.0075::81:0.016:mirror;\
     0x3391a39a1b508e54a361924a26056c01c1c2c07d:Reljoo:0.0025:9.5::0.016:mirror"
        .to_string()
}
fn d_copy_safety_gate() -> bool {
    true
}
fn d_scale_in_max_mult() -> f64 {
    3.0
} // B4: "up to 3x scale-in per token" (A4's decision)
fn d_copy_shadow_revm() -> bool {
    true
}
fn d_copy_allow_factory_scan_fallback() -> bool {
    true
}

fn d_chain_id() -> u64 {
    4663
}
fn d_max_slippage_bps() -> u64 {
    2500
} // 25%; the outer bound on a single live BUY
fn d_recon_tolerance_bps() -> u64 {
    500
} // 5%; absorbs normal fee-on-transfer gaps

impl Config {
    pub fn from_env() -> Result<Self> {
        dotenvy::dotenv().ok();
        Ok(envy::from_env::<Config>()?)
    }
}

// Hand-rolled rather than derived so `hot_wallet_key` can never be printed in
// cleartext via a stray `{:?}`/`tracing::debug!(?cfg, ...)` — everything else
// mirrors what `#[derive(Debug)]` would have produced.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("database_url", &self.database_url)
            .field("alchemy_ws", &self.alchemy_ws)
            .field("alchemy_rpc", &self.alchemy_rpc)
            .field("sequencer_feed_ws", &self.sequencer_feed_ws)
            .field("sequencer_rpc", &self.sequencer_rpc)
            .field("copy_fixed_gas_limit", &self.copy_fixed_gas_limit)
            .field("public_rpc", &self.public_rpc)
            .field("server_bind", &self.server_bind)
            .field("max_haircut_bps", &self.max_haircut_bps)
            .field("min_liq_wei", &self.min_liq_wei)
            .field("liquidity_watch_ttl_secs", &self.liquidity_watch_ttl_secs)
            .field("min_pool_supply_pct", &self.min_pool_supply_pct)
            .field("scout_size_wei", &self.scout_size_wei)
            .field("outcome_batch_max", &self.outcome_batch_max)
            .field("outcome_eval_timeout_secs", &self.outcome_eval_timeout_secs)
            .field("outcome_max_eval_failures", &self.outcome_max_eval_failures)
            .field("outcome_tracker_enabled", &self.outcome_tracker_enabled)
            .field("exec_mode", &self.exec_mode)
            .field("scout_entry_wei", &self.scout_entry_wei)
            .field("confirm_add_wei", &self.confirm_add_wei)
            .field("max_concurrent_positions", &self.max_concurrent_positions)
            .field("max_total_at_risk_wei", &self.max_total_at_risk_wei)
            .field("per_token_max_wei", &self.per_token_max_wei)
            .field("daily_loss_breaker_wei", &self.daily_loss_breaker_wei)
            .field("tp1_mult", &self.tp1_mult)
            .field("tp2_mult", &self.tp2_mult)
            .field("tp_sell_pct", &self.tp_sell_pct)
            .field("trailing_drawdown_pct", &self.trailing_drawdown_pct)
            .field("stop_loss_pct", &self.stop_loss_pct)
            .field("max_hold_secs", &self.max_hold_secs)
            .field("tp1_add_reinvest_pct", &self.tp1_add_reinvest_pct)
            .field("tp1_add_max_entry_mult", &self.tp1_add_max_entry_mult)
            .field("exit_slippage_ladder_bps", &self.exit_slippage_ladder_bps)
            .field("stuck_blocks", &self.stuck_blocks)
            .field("paper_auto_entry", &self.paper_auto_entry)
            .field("paper_auto_min_score", &self.paper_auto_min_score)
            .field("entry_max_multiple", &self.entry_max_multiple)
            .field("entry_max_age_secs", &self.entry_max_age_secs)
            .field("entry_max_buyers_per_min", &self.entry_max_buyers_per_min)
            .field("entry_min_mc_weth", &self.entry_min_mc_weth)
            .field("strategy", &self.strategy)
            .field("leader_ws_staleness_secs", &self.leader_ws_staleness_secs)
            .field("copy_leaders", &self.copy_leaders)
            .field("copy_safety_gate", &self.copy_safety_gate)
            .field("scale_in_max_mult", &self.scale_in_max_mult)
            .field("copy_shadow_revm", &self.copy_shadow_revm)
            .field("hot_wallet_key", &"[REDACTED]")
            .field("swapper_address", &self.swapper_address)
            .field("swapper_v2_address", &self.swapper_v2_address)
            .field("swapper_v4_address", &self.swapper_v4_address)
            .field("chain_id", &self.chain_id)
            .field("max_slippage_bps", &self.max_slippage_bps)
            .field("recon_tolerance_bps", &self.recon_tolerance_bps)
            .field("rug_resim_interval_secs", &self.rug_resim_interval_secs)
            .field(
                "admin_token",
                &if self.admin_token.is_empty() {
                    "[UNSET]"
                } else {
                    "[REDACTED]"
                },
            )
            .field(
                "gmgn_api_key",
                &if self.gmgn_api_key.is_empty() {
                    "[UNSET]"
                } else {
                    "[REDACTED]"
                },
            )
            .field("float_min_v2_eth", &self.float_min_v2_eth)
            .field("float_target_v2_eth", &self.float_target_v2_eth)
            .field("float_min_v3_eth", &self.float_min_v3_eth)
            .field("float_target_v3_eth", &self.float_target_v3_eth)
            .field("float_min_v4_eth", &self.float_min_v4_eth)
            .field("float_target_v4_eth", &self.float_target_v4_eth)
            .field(
                "float_rebalance_interval_secs",
                &self.float_rebalance_interval_secs,
            )
            .field(
                "float_rebalance_cooldown_secs",
                &self.float_rebalance_cooldown_secs,
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 6 fields with no `#[serde(default = ...)]` — everything else in
    /// [`Config`] falls back to its default, so this is the minimum
    /// `envy::from_iter` needs to succeed.
    fn required_env() -> Vec<(String, String)> {
        [
            ("DATABASE_URL", "postgres://x"),
            ("ALCHEMY_WS", ""),
            ("ALCHEMY_RPC", ""),
            ("SEQUENCER_FEED_WS", ""),
            ("PUBLIC_RPC", ""),
            ("SERVER_BIND", "127.0.0.1:8080"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    /// Regression test for a real bug caught in a live boot smoke test
    /// (2026-07-14): `envy` maps a field to its env var by upper-casing the
    /// field's (serde) name VERBATIM — an un-renamed `admin_token` field
    /// reads `ADMIN_TOKEN`, not `RADAR_ADMIN_TOKEN`, so `/control/*` stayed
    /// wide open even with the env var set and the code otherwise compiling
    /// and every unit test (which never exercises `envy` itself) passing.
    /// This test exercises the real deserialization path end to end.
    #[test]
    fn radar_admin_token_env_var_is_actually_wired_to_admin_token_field() {
        let mut vars = required_env();
        vars.push(("RADAR_ADMIN_TOKEN".to_string(), "sekret".to_string()));
        let cfg: Config =
            envy::from_iter(vars).expect("envy should deserialize with the required fields set");
        assert_eq!(cfg.admin_token, "sekret");
    }

    /// Unset stays empty (fail-open default — see the field's doc comment),
    /// not an error and not accidentally picking up a bare `ADMIN_TOKEN`.
    #[test]
    fn admin_token_defaults_to_empty_when_unset() {
        let cfg: Config = envy::from_iter(required_env())
            .expect("envy should deserialize with only the required fields set");
        assert_eq!(cfg.admin_token, "");
    }
}
