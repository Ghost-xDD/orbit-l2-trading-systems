# Memecoin Radar — Project Status

_Last updated: 2026-07-13. Everything below — Phase 1, the swap feed, the
pending-liquidity watcher, launch-time `pool_supply_pct` pinning, and the alert
reliability/interpretability fixes — is merged to `main` and pushed
(`2c47ceb`). M4 (entry engine) landed and deployed 2026-07-13; see the execution-phase
entries near the bottom and the full-population score-band re-analysis (253 trades) for
the latest state. M3 (executor) also landed and merged 2026-07-13, live-validated with
a real dust round-trip on Robinhood Chain (see the exposure re-derivation + promotion-gate
follow-up near the bottom) — M5 (small-stakes live) is now the active milestone, started
by explicit operator decision ahead of the full promotion-gate bar; see that follow-up._

## TL;DR

Phase 1 (the **Discovery Terminal**) is built and has been **validated live against
Robinhood Chain**. The system detects new Uniswap V3 launches, runs a honeypot/safety
gate, persists everything, labels outcomes, and serves a dashboard + optional Telegram
alerts. It has **no trading** — it observes only.

Original live-run verdict: detection + safety gating worked on real launches, but
ranking/alerts were inert because the scorer had no swap-feed input (Finding 3 below).
**That gap is now closed** — see "Follow-up: live swap feed wired" — and verified live
to produce a non-zero, swap-driven score (20) from real decoded trades on an active
pool.

The remaining Finding 1 blocker — the liquidity floor rejecting essentially everything
— is **also now closed**: see "Follow-up: pending-liquidity watcher" below. Verified
live end-to-end: a real launch went `Pending` (0 WETH at gate time), crossed the
recalibrated floor via organic buy-swaps ~2s later, re-ran the full gate (including a
fresh honeypot sim), and **passed** (1 bps haircut, 69% supply in pool) — the first
token in this project's live testing to pass entirely through the corrected gate.

A second, related bug surfaced while spot-checking that fix (`pool_supply_pct` read
live instead of at launch time) is also **now closed** — see "Follow-up:
`pool_supply_pct` pinned to launch time" below.

Telegram alerts have now fired live, end to end, multiple times — the last blocker in
"Where we are" is closed. Two more bugs turned up from watching that live traffic and
are also closed: a silently-dropped alert (the WS broadcast has no buffering — see
"Follow-up: alert delivery reliability") and a genuinely misleading message body (raw
signal dump that read unmeasured Phase-1 signals as bad news about the specific token —
see "Follow-up: alert interpretability"). A deployment plan (not yet provisioned) is
also now written up — see `docs/DEPLOYMENT.md`.

## What we accomplished

### Phase 1 build (Tasks 1–15, all complete)

| Area            | What shipped                                                                                                                                                                                                                                                                             |
| --------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Ingestion**   | Reconnecting WebSocket log subscription to the Uniswap V3 factory (`core/src/chain/ingestion.rs`).                                                                                                                                                                                       |
| **Detector**    | Decodes `PoolCreated` → `TokenLaunch`, with topic0 guard and WETH-token0/token1 handling (`core/src/detector.rs`).                                                                                                                                                                       |
| **Safety gate** | revm buy→transfer→sell honeypot simulation (`safety/simulate.rs`), bytecode selector screen anchored to the PUSH4 dispatcher (`safety/bytecode.rs`), and liquidity structure checks (`safety/liquidity.rs`). Any failure = hard reject.                                                  |
| **Scoring**     | On-chain opportunity score (buyer shape + structural), rescaled honestly over the currently-attainable range (`core/src/scoring.rs`, `metrics.rs`). Originally unfed in Phase 1 (score always 0 live) — now fed by a live per-pool swap subscription, see the swap-feed follow-up below. |
| **Pipeline**    | End-to-end per-launch flow: gate → persist/broadcast verdict → timed scoring window at 30s/30s/60s/180s (`core/src/pipeline.rs`).                                                                                                                                                        |
| **Storage**     | Postgres schema + store layer: `launches`, `safety_verdicts`, `scores`, `outcomes` (`core/migrations/`, `core/src/store/`).                                                                                                                                                              |
| **Outcomes**    | Re-checks launched tokens and labels them `rugged`/`died`/`survived`/`ran` (`core/src/outcomes.rs`), the last now backed by a real launch-price baseline (see Next steps #1) for launches detected since 2026-07-12; earlier rows still fall back to unknown-return.                     |
| **Server**      | Axum `/health` + `/ws` broadcast feed (`core/src/server.rs`).                                                                                                                                                                                                                            |
| **Terminal**    | Next.js live scanner table + per-token drill-down (`terminal/`).                                                                                                                                                                                                                         |
| **Alerts**      | Telegram bot with pure, tested `shouldAlert`/`formatAlert`; won't start without a token (`terminal/bot/`).                                                                                                                                                                               |
| **Ops**         | `docker-compose.yml` (Postgres) + operator `README.md`.                                                                                                                                                                                                                                  |

### Live validation against Robinhood Chain (2026-07-12)

Ran the full stack against the live Alchemy endpoint (chain ID 4663) with local
Postgres. Observed, over a short window:

- **WS feed healthy:** ~298 blocks + 2 `PoolCreated` events in 30s (~4 launches/min).
- **29 launches** detected and gated end-to-end.
- Default-threshold gate rejected **100%**: 10 insufficient-liquidity, 7
  honeypot/unsellable (revm sim), 3 `mint` bytecode.
- After recalibration (see Finding 1), **2 tokens passed**: one at **9 bps**, one at
  **198 bps** — the 198 bps exactly matches the spec's validated clean-token signature.
- **Outcome tracker** labeled 18 tokens: 8 `died`, 6 `rugged`, 4 `survived`.
- `/health` served `ok`; scoring window fired on schedule for passed tokens.

## Key findings from going live

### Finding 1 — the liquidity floor is miscalibrated for this chain (RESOLVED — see follow-up below)

Real launches here carry **0.001–0.01 WETH** of liquidity; the default `min_liq_wei`
is **2 WETH (~$7k)**, orders of magnitude too high, so it rejects essentially
everything. This chain is currently dominated by micro-liquidity/dust launches.
The original hypothesis here ("gate on the first `Mint`") turned out to be wrong once
checked against live data — see the follow-up for what's actually true and what was
built instead.

### Finding 2 — config knobs were uncrashable-to-set (FIXED, commit `e73ae9f`)

`min_liq_wei` and `scout_size_wei` are `u128`, which `envy` can't deserialize from an
env string — so setting `MIN_LIQ_WEI`/`SCOUT_SIZE_WEI` crashed startup (defaults only
worked because they bypass parsing). Fixed with a `deserialize_with` string parser;
both are now genuinely tunable.

### Finding 3 — ranking/alerts are inert on live data (RESOLVED — see follow-up below)

The scoring window runs, but every live score is **0**: the metrics accumulator is
**not fed by a live per-pool `Swap` subscription**, so it has no buyer/activity data.
Score explanations honestly say so (`[phase1: live swap feed not wired …]`).
Consequence: on live data the system can detect and safety-gate, but **cannot rank or
fire Telegram alerts** (threshold 75) until the swap feed lands.

### Finding 4 — free-tier RPC limits (RESOLVED — see Next steps #3 below)

The Alchemy key is free-tier: `eth_getLogs` is capped to a **10-block range**. This
only blocks the Phase 2 _backfill_ path; the live WS subscription is unaffected.

Resolved by the Pay As You Go upgrade (2026-07-12): the range cap rises to up to
10,000 blocks on non-major chains, so the Blockscout-archive workaround this backfill
path relied on (see the `pool_supply_pct` and pending-liquidity follow-ups below) may
no longer be necessary — not revisited yet.

## Where we are

- **Working live today:** detection → honeypot/safety gate → persistence → outcome
  labeling → **swap-fed scoring** → dashboard + `/health`/`/ws` → **Telegram alerts**
  (confirmed fired end to end on real launches, reliably — see the two follow-ups
  below). The AWS deployment now runs the bot using the validated token/chat target;
  local polling was stopped to ensure Telegram has only one `getUpdates` consumer.
- **Still not working live:** the smart-wallet list (deferred until the outcome dataset
  can rank wallets). Funding-source resolution is now **code-complete** (execution-plan
  M2) and resolves live whenever Alchemy is configured; `ran` labels and per-horizon
  returns now DO work live
  going forward (2026-07-12 launch-price baseline fix) but only for launches
  detected after the fix — pre-fix rows still have no baseline;
  smart-wallet detection (blocked on a backfilled list) — both of the latter show up
  explicitly as "not measured" in the score breakdown now, not as a silent 0.
- **No real-money execution in production yet, but the path now exists:** M3 (hot
  wallet, `RadarSwapper` contract, nonce/replacement, live crash reconciliation) is
  merged to `main` and live-validated with a real dust round-trip — see the exposure
  re-derivation + promotion-gate follow-up below. Production is still on pre-M3 code
  and `mode='paper'`; deploying M3 + the resized exposure defaults + switching to
  `confirm` mode is the active M5 work.
- **AWS deployment live (2026-07-12):** `t4g.small` in empirically-confirmed
  `us-east-1`, stable Elastic IP `<server-ip>`, SSM-only administration,
  least-privilege Parameter Store access, Docker Compose under systemd, and external
  HTTP 200 verification for both dashboard and health endpoint. Postgres, core, and
  dashboard are healthy; the Telegram bot is also running. The local core is stopped,
  its 1,609-launch database was restored as the production base, and three AWS-only
  launches from the handoff window were merged without losing either side. Encrypted,
  versioned S3 backups, a nightly `pg_dump` timer, a host-level Telegram health monitor,
  and an EC2 status-check alarm are now active. See `docs/DEPLOYMENT.md` for details.

## Follow-up: supply-distribution gate recalibrated (2026-07-12)

Two more real tokens (sourced from X) were spot-checked live with a new `gate_check`
manual tool (`core/src/bin/gate_check.rs`): both were clean, non-honeypot, sellable at
**198 bps** with 1.86/2.70 WETH of real pool liquidity — but both sat at **43-45%** of
supply in-pool and were hard-rejected by the default `min_pool_supply_pct` (60%).

This confirmed Finding 1 generalizes beyond dust launches: the 60% floor was a Phase-1
guess made before any live data, and it silently drops legitimate, tradeable tokens
whose teams keep meaningful supply off-pool at launch (marketing/CEX/insider
allocations) without that supply being a honeypot or a rug in progress.

**Change made:**

- `min_pool_supply_pct` default lowered **60 → 25**. This is now a narrow hard floor
  (catches only pools holding a sliver of supply, where any single holder can nuke
  the pool) rather than a "majority must be in-pool" demand.
- The fuller 25-70% range moved from a gate rejection to a **scoring signal**: a new
  distribution term (0..5, linear ramp from the 25% floor to 70% "full credit") in
  `scoring::score_token`, using `pool_supply_pct` now persisted on every safety
  verdict (`safety_verdicts.pool_supply_pct`, migration `0002`) instead of being
  computed and discarded.
- `Verdict` gained `pool_supply_pct: Option<u8>`, threaded through
  `safety::evaluate`/`reject`, `Store::insert_verdict`, and into
  `MetricsAccumulator::snapshot` → `TokenMetrics` → the scorer.

This is exactly the kind of empirical recalibration `docs/STATUS.md` originally
flagged (see Finding 1): defaults picked before live data get corrected once live
data exists. The `gate_check` tool now makes this cheap to keep doing — any token can
be spot-checked against current config without waiting for live detection.

## Follow-up: live swap feed wired (2026-07-12, branch `feat/phase2-swap-feed`)

Closes Finding 3. Added `core/src/chain/swaps.rs`: decodes Uniswap V3 `Swap` events
(topic0 verified against a real Robinhood Chain log) into buy/sell + amounts +
in-range liquidity, and `stream_pool_swaps` subscribes to one pool's swaps the same
way `stream_logs` does (same reconnect/backoff characteristics and limitations).

- `pipeline::run` now spawns a per-pool swap subscription for every launch that
  **passes** the gate and drains it live into `MetricsAccumulator` during the existing
  30s/30s/60s/180s scoring checkpoints, instead of scoring an accumulator that was
  never fed.
- `MetricsAccumulator` gained `record_swap`: tracks unique buyers/sellers, per-buyer
  bought amounts (a demand-side top10 concentration proxy — see caveat below), and a
  liquidity-growing trend from the pool's in-range liquidity across swaps.
- **Honesty fix while wiring this:** the live swap feed can decode buys/sells but
  cannot resolve _funding sources_ (that needs tx-origin/tracing, not just Swap logs).
  The old scorer conflated "0 funding sources" with "definitely sybil" and zeroed the
  entire buyer-shape component. Split it into `velocity` (buyers/min, always live) +
  `funding_bonus` (sybil-resistance, only when `funding_resolved`), so an
  unresolved-but-busy crowd scores meaningfully instead of collapsing to 0.
  `ATTAINABLE_MAX` rescaled accordingly (45, i.e. velocity 20 + structural 25 — funding
  diversity 10 and smart-wallets 25 stay at 0 until wired).
- **Caveat on `top10_pct`:** now measures share of _tokens bought so far_ held by the
  top 10 buyers (demand-side), not actual current holder balances — sells, transfers,
  and CEX flows are invisible to a swap-only view. Documented on the field; true
  holder-balance concentration is a Phase 2+ enrichment (would need periodic
  `balanceOf` sampling or an indexer).
- Added `core/src/bin/swap_probe`: a manual CLI that runs the exact production
  `stream_pool_swaps` → `record_swap` → `score_token` path against any pool, for
  spot-checking without waiting for a fresh launch to both pass the gate and trade.

**Verified live**, not just built: a decode test uses a real captured Swap log (topic0

- exact amounts). Investigated and ruled out an Alchemy-RPC/rate-limit explanation for
  an initial "0 swaps" probe result: 4 fully concurrent WS connections on the free-tier
  key ran cleanly with zero drops, and an address-filtered subscription was shown to
  match a general (unfiltered) feed exactly for the same pool in the same window — so
  filtering isn't the issue. The actual cause was pool-level burstiness (a pool with 132
  swaps in 20s went quiet 40s later; normal for these launches). Re-probing a pool active
  _at that moment_ with `swap_probe` decoded **82 real swaps in 30s** — correct buy/sell
  classification, real trader addresses, real amounts — and produced **score=20**, where
  Phase 1 would have been permanently 0. Full unit suite (34 tests) green, including new
  swap-decode, metrics, and scoring tests.

## Follow-up: pending-liquidity watcher (2026-07-12, branch `feat/phase2-swap-feed`)

Closes Finding 1, properly this time. Before building anything, re-verified the
original hypothesis ("re-gate on the `Mint` event") against live chain data and found
it was **wrong**:

- Fetched a real `Mint` log for the pool behind two previously-flagged clean tokens.
  Its block number was **identical** to the `PoolCreated` block (delta 0) — not
  minutes later as assumed.
- Decoded its `amount0`/`amount1`: **entirely one-sided** (~1B tokens, **0 WETH**).
  Confirmed the same shape on two more pools (one of which stayed dust forever). The
  initial LP mint on this chain seeds the pool with 100% of the meme-token side and
  zero counter-liquidity.
- Pulled a pool's **full log history** via the Blockscout API (sidesteps the
  free-tier `eth_getLogs` 10-block cap): 273 logs, exactly **one** `Mint` — the
  initial one — and everything else `Swap`. There is no second `Mint` to watch for.

**Conclusion:** WETH liquidity accumulates _purely_ through organic buy-swaps, not
through any further liquidity-add event. A `Mint`-subscription watcher would have
waited forever on every launch.

**What was built instead** (`core/src/watcher.rs`, `core/src/safety/mod.rs`,
`core/src/pipeline.rs`):

- The gate is reordered: bytecode screen → liquidity/structure checks → simulation
  (previously sim ran first). Running the honeypot sim against near-empty reserves
  was both wasteful and misleading (a buy against ~0 liquidity can revert/behave
  nonsensically and get mislabeled "honeypot").
- `safety::check_liquidity` now returns a typed `LiquidityReject` distinguishing the
  one recoverable condition (`InsufficientLiquidity` — timing, not a defect) from the
  permanently-disqualifying ones (`LpHeldByDeployer`, `LowSupplyInPool`).
- The gate's result is now a `GateOutcome` (`Pass` / `Reject` / `Pending`) rather than
  a plain `Verdict`. `Pending` is not persisted as a terminal verdict.
- `watcher::watch_for_liquidity` subscribes to the pool's live swaps (reusing
  `chain::swaps::stream_pool_swaps` — the exact same feed already wired for scoring,
  not a new subscription type) and tracks a running WETH-balance estimate purely from
  decoded swap deltas (buys add, sells subtract — no extra RPC polling). Returns as
  soon as the estimate crosses `min_liq_wei`, or times out after
  `liquidity_watch_ttl_secs` (default 900s / 15 min).
- On crossing, `pipeline::handle_pending` re-runs the **full** gate — fresh RPC reads
  plus a real honeypot simulation — before treating it as a pass. A token that waits
  for liquidity before revealing itself as a honeypot still gets caught; crossing the
  WETH floor alone is never sufficient to pass.
- `min_liq_wei` recalibrated **2 WETH → 0.25 WETH**: no longer "how much the deployer
  seeded" (nothing is seeded) but "how much organic buy interest has shown up so far",
  set to ~12x `scout_size_wei` to keep our own probe buy's price impact reasonable.

**Verified live**, not just built: ran the full binary against the live feed. Within
15s, a real launch (`0xd8ff1f...`) hit `Pending` at 0 WETH, crossed the floor ~2.3s
later (a sniper-bot burst, consistent with `blockNumber` deltas on-chain), the full
gate re-ran, and it **passed**: 1 bps haircut, 69% supply in pool — persisted and
broadcast exactly like a normal pass. Confirmed via Blockscout that no further
launches occurred in the rest of the smoke window (not a stall). New/updated unit
tests (`safety_static.rs`, `watcher.rs`) cover: `Pending` vs the two permanent-reject
reasons staying independent of the liquidity amount, and the saturating estimate
arithmetic. Full suite green (44 tests, `cargo test`; `store.rs` needs
`TEST_DATABASE_URL`, as before).

**Known caveat (RESOLVED — see follow-up below):** `pool_supply_pct`'s hard floor
(25%, see Finding-1-adjacent follow-up above) only ever _decreases_ after launch (buys
pull tokens out of the pool), so a token that trades heavily for a while can later
fail that check even though nothing adverse happened — observed live on MANHOOD, now
at 13% after being bought down from its original 43%.

## Follow-up: `pool_supply_pct` pinned to launch time (2026-07-12)

Closes the caveat above. The check was always meant to answer "did the team keep a
dangerous chunk of supply off-pool at launch?" — but reading it live conflates that
with "how much has since been bought," which is the opposite signal (heavy buying is
bullish, not a red flag). Confirmed live: MANHOOD read as **13%** live but was
**87%** at its actual pool-creation block (`7152352`, found via the pool contract's
`creation_transaction_hash` on Blockscout) — the live read would keep getting _worse_
the more successful the token became, which is backwards.

**Change made:**

- `chain::pool_token_supply_pct_at_block` added: same calculation, pinned to a
  specific historical block via `alloy`'s `CallBuilder::block(BlockId)` instead of
  reading `latest`.
- `pipeline::run_gate` takes a new `pinned_supply_pct: Option<u8>` parameter. The
  _first_ gate call per launch (within ~1-2s of `PoolCreated` — effectively launch
  time) passes `None` and its reading becomes the pin; every later re-gate (the
  pending-liquidity watcher's re-check) passes that pinned value through instead of
  re-reading a now-decayed live balance.
- `gate_check` takes an optional `launch_block` CLI argument to reconstruct the
  launch-time value for a token being spot-checked long after the fact (resolves the
  pool's creation block via Blockscout, not a 10-block-capped log scan).

**Design decision, made explicit:** with launch-time measurement, normal launches
here mint ~100% of supply into the pool, so the 25% floor becomes a pure "insider
pre-allocation" filter — it now only catches a team that withheld the large majority
of supply _before anyone could buy_, not "supply that left the pool because people
bought it." Shipped at 25% rather than raised, so the persisted per-launch data (now
recorded at the correct, immutable value) can show where the real cutoff should be
before moving it — the same empirical-first approach as the original 60→25
recalibration. The scorer's distribution term (ramped 25→70%) will need a matching
re-anchor once that data exists, since launch-time values cluster much higher than the
live values it was tuned against; not done yet, flagged in Next steps.

**Verified live:** ran `gate_check` against MANHOOD both ways — without `launch_block`
it reads 13% and rejects; with `launch_block=7152352` it reads 87% (reconstructed) and
**passes** at 198bps, matching this project's earlier validated clean-token signature.
Full suite still green (44 tests) after the signature change.

## Follow-up: alert delivery reliability (2026-07-12)

Telegram alerts started firing live (score ≥75 on real launches — e.g. a real
`SadFrog` token at 75, another unrelated token at 76). Watching that traffic surfaced a
silent miss: a score row landed cleanly in Postgres (`id=128`, no gap in the sequence
around it) but its Telegram alert never fired, with **no error logged on either side**.

**Root cause:** the bot's only source was `radar-core`'s live WS broadcast
(`tokio::sync::broadcast`), which does not buffer or replay — `Sender::send` only
delivers to receivers connected at that exact instant. A burst of ~7 checkpoints landing
within about a minute (multiple tokens scoring near-simultaneously) is exactly the kind
of moment a momentary socket hiccup drops something invisibly, with nothing to catch it.

**Fix (`terminal/bot/telegram.ts`):** added a 15s poll against `scores` as a safety net
alongside the WS listener, using a `lastSeenScoreId` cursor (starts at "now" on boot —
alerts are still not retroactive). Both paths funnel through the same
`handleScoreEvent`, so a WS-delivered alert makes the poll a harmless no-op (Telegram's
"message not modified" is swallowed), and a WS-dropped one gets caught within one poll
interval instead of being lost for good. Also fixed, same investigation: a token sitting
above threshold across multiple 30-300s checkpoints used to fire a brand-new message
each time — now one message per token, **edited in place** as later checkpoints refine
the score.

## Follow-up: alert interpretability (2026-07-12)

User feedback on a real fired alert: the message was a raw dump of internal scoring
variables with no interpretation, and — worse than merely unhelpful — actively
misleading. `"funding unresolved; 0 smart wallet(s) early"` reads like a specific
finding about _that_ token, when both signals are unwired for **every** token in Phase 1
(see `scoring::ATTAINABLE_MAX`) and always read that way regardless of the token.

**Fix, two parts:**

- **`core/src/types.rs` + `scoring.rs` + migration `0003`:** `Score` now carries the
  individual signals as typed fields (`buyers_per_min`, `buy_sell_ratio`,
  `liquidity_growing`, `funding_resolved`, `pool_supply_pct_at_gate`, `haircut_bps`) in
  addition to the existing prose `explanation`, and they're persisted to `scores` so the
  DB-poll fallback above has full parity with the WS path instead of degrading to a bare
  score with no breakdown.
- **`terminal/bot/telegram.ts`:** `formatAlert` renders each signal as an _interpreted
  label_ using the same thresholds `scoring::score_token` uses for credit (velocity's
  40/min cap, pressure's 2.5x cap, concentration's 30% floor, distribution's 25-70%
  ramp) — e.g. "🔥 very high" velocity instead of a bare "110/min" — so a label can never
  contradict the score it's explaining. Unresolved-in-this-phase signals get one
  explicit line ("Funding-source & smart-wallet checks aren't live in Phase 1 — not a
  mark against this token") instead of being rendered as if they were findings. Also
  added the previously-missing safety-gate result (haircut bps) and chart/explorer links
  (`pool_address` added to the broadcast so the bot, which has no other way to reach it,
  can build a DexScreener/Blockscout link without a second lookup).

**Verified:** new unit tests assert the interpreted labels appear and that the
misleading phrasing (bare "0 smart wallet") does not; Rust test suite green; live
end-to-end preview rendered against the real token/values from the user-reported alert.

## Next steps (priority order)

1. ~~**Launch-price baseline** so `outcomes` can compute returns and emit `ran`~~ —
   **DONE (2026-07-12).** `PoolCreated`/gate time turned out to be unusable for this
   (pool has ~0 WETH then), so the baseline is pinned from the token's first
   observed *post-gate* swap instead (`pipeline.rs` + `chain::swaps`' newly-decoded
   `sqrtPriceX96`), persisted once to `launches.launch_price_weth`. `outcomes.rs`
   now computes a real `return_mult` against a fresh `slot0()` read, and
   `return_5m/1h/24h` freeze on first write past each horizon rather than staying
   NULL forever. Deferred: backfilling `launch_price_weth` for the 367 launches
   that predate this migration (they keep the old NULL/unknown-return fallback).
2. **Funding-source resolution** (tx-origin/tracing) to unlock the sybil-resistance
   score component and true funding-diversity signal — was the largest remaining
   "not wired" piece in scoring. **DONE (2026-07-12): execution-plan Milestone 2
   code-complete.** Each buy's tx is traced off the hot path to its true originator
   (`eth_getTransactionByHash`) and first funder (`alchemy_getAssetTransfers`),
   cached write-once in `wallet_funding_edges`, and folded back into the scorer:
   `funding_resolved` now flips true live and the funding-diversity weight (10) is
   added to the attainable max per-snapshot. Runs only with Alchemy configured;
   live column verification (`funding_sources > 0`, distinct from buyer count)
   happens during the forward paper burn-in.
3. ~~**Decide the Alchemy tier**~~ — **DONE (2026-07-12): upgraded to Pay As You Go.**
   Checked the dashboard before deciding (empirically, not guessed): monthly CU use was
   fine (3.27M/30M, ~11%), but the 7-day **peak throughput had already hit 858 CU/s
   against the free tier's 500 CU/s base** — and that peak predates the outcome-tracker
   concurrency change above (5 concurrent sims/tick), which was expected to push bursts
   higher, not lower. PAYG's 10,000 CU/s base removes that ceiling (~11.6x the observed
   peak), and also unlocks the Trace/Debug API (free tier has neither), which item 2
   above needs. `getLogs` range also rises from a flat 10-block cap to up to 10,000
   blocks on non-major chains — the Blockscout-archive backfill workaround for Finding 4
   may no longer be necessary; worth revisiting whether native `eth_getLogs` backfill is
   now simpler. Cost at current usage is trivial (low single-digit $/mo at $0.45/M CU).
   After the local-to-AWS database migration, an AWS-only observation still caught
   explicit 429 compute-unit-per-second responses while the restored historical outcome
   backlog ran in 20-token bursts. Production now sets `OUTCOME_BATCH_MAX=4` (down from
   20): a 3-minute observation confirmed zero 429s while keeping pace with the ~4
   launches/min inflow. Note the "backlog" is mostly historical: of ~1,500 launches past
   the 5m horizon without a `return_5m`, only ~6 are actually drainable — the rest predate
   the launch-price baseline fix and can never be labelled, so the health monitor's
   backlog check is scoped to `launch_price_weth IS NOT NULL` rows to avoid false alarms.
4. ~~Task supervision so `/health` reflects ingestion liveness (avoid "green but
   dead")~~ — **DONE (2026-07-12)** as Milestone 0 of the execution plan. Added
   `core/src/supervise.rs` (restart-with-backoff + per-task `tokio::watch`
   heartbeats); `main.rs`'s ingestion + outcome-tracker loops are now supervised;
   `/health` returns a per-task staleness report and **503 when degraded**, so the
   external uptime monitor in `docs/DEPLOYMENT.md` is now trustworthy, not just
   green.
5. Re-anchor the scorer's distribution term (currently ramped 25→70%, tuned against
   the old live-read semantics) now that `pool_supply_pct` means launch-time
   allocation and clusters much higher.
6. Once enough launches are recorded with the corrected launch-time value, revisit
   whether 25% is still the right hard floor, or whether the empirical distribution
   supports raising it now that it's measuring the right thing.
7. ~~**Provision the deployment** described in `docs/DEPLOYMENT.md`~~ — **DONE
   (2026-07-12).** AWS is the sole active core workload; the laptop core is stopped and
   production now contains the migrated historical dataset plus the handoff delta.
8. **M3 (executor)** — the real transaction path. Currently blocking everything below
   it: no live wallet/signer path exists yet, so `mode='auto'`/`confirm` behave exactly
   like `paper` (see execution-plan decision 6). In progress.
9. **Re-derive exposure defaults for a $100 pilot envelope** (not a rough scale-down) —
   `scout_entry_wei`, `max_concurrent_positions`, `per_token_max_wei`,
   `max_total_at_risk_wei`, `daily_loss_breaker_wei` are all currently sized for a
   bankroll far larger than $100 (see the live-pilot sizing follow-up above). Needs
   real gas-cost numbers from M3 before a final size can be picked, not just a
   proportional guess.
10. **Re-run the promotion-gate analysis against M4's own burn-in data** once it has a
    week of history, rather than trusting the pre-M4 crude-auto-entry calibration for
    an M5 go-live decision (execution-plan decision 9's deferred item).

## Known Phase-1/2 simplifications (documented, not hidden)

- Scorer smart-wallet signals and funding-source diversity are sourced from
  unresolved/empty inputs (rescaled honestly via `ATTAINABLE_MAX`, not faked).
- `top10_pct` is a demand-side (bought-so-far) concentration proxy, not true holder
  balances — see the swap-feed follow-up above.
- Ingestion and the per-pool swap subscription both reconnect but do not backfill the
  reconnect gap, and neither handles reorgs. The pending-liquidity watcher's WETH
  estimate is derived from the same feed, so a missed swap can leave it briefly wrong
  — bounded by the fact that crossing the floor always triggers a fresh on-chain
  re-check before anything is trusted (see above).
- ~~Background tasks are unsupervised; `/health` is not ingestion-aware.~~
  **Resolved (2026-07-12, execution-plan M0):** ingestion + outcome-tracker loops
  run under `supervise::spawn_supervised` (restart-with-backoff + heartbeats) and
  `/health` is now per-task liveness-aware (503 when a task goes stale). Caveat: the
  ingestion heartbeat beats per launch, so a genuinely quiet chain (>5min with no
  `PoolCreated`) reads as degraded — intended as the "dead feed" signal, tuned by
  `INGESTION_STALENESS`.
- `outcomes` returns stored `NULL` (unknown) rather than fabricated when no launch-price
  baseline exists for a token (pre-2026-07-12 launches; any token passed-but-never-traded).
- The scorer's distribution term is still ramped 25→70%, tuned against the old
  live-read `pool_supply_pct` semantics — now that the value is pinned to launch time
  and clusters much higher, that ramp needs re-anchoring (see Next steps).
- `radar-core`'s WS broadcast (`/ws`) is a bare `tokio::broadcast` with no buffering or
  replay — any consumer's dropped connection means a permanently missed message with no
  error on either side (this is how the Telegram alert miss in the follow-up above
  happened). The Telegram bot now has a DB-poll safety net so it's no longer exposed to
  this; nothing else consumes the WS today, but a future consumer would inherit the same
  gap unless it does the same.

The milestones below are the design record for this phase.

**Execution phase — M0 + M1 landed (2026-07-12):** the exits-first plan's first two
milestones are code-complete. **M0** (foundations): task supervision + liveness-aware
`/health`, master/kill switch (`control` table + REST), positions/orders schema, and
execution config. **M1** (paper exit engine): a paper fill engine priced by the revm
round-trip sim; a per-position watch task driven by a pure, unit-tested exit policy
(`decide_exit`: TP ladder → trailing → stop → time decay, rug watchers on top); crash
recovery that respawns watchers on boot; position events on `/ws` + Telegram
alerts/commands (`/positions`, `/kill`, `/resume`, `/mode`); and a manual
`POST /control/paper-enter` hook to start burning the exit machinery in on real
launches. **No real money path yet** — everything is `mode='paper'` with simulated
fills. M2 (funding-source resolution) is now code-complete too. The forward paper
burn-in has since run on AWS (104 closed paper positions, +0.44 WETH realized —
see the `PAPER_AUTO_MIN_SCORE` recalibration below). Next: **M4 (entry engine,
paper) then M3 (executor)** — ordering swapped from the original numbering, with
funding diversity demoted to a recorded signal and the staleness cutoff re-anchored
4x→10x from burn-in data.

**Execution phase planned (2026-07-12):** exits-first. Key decisions: exit machinery before entries; forward paper trading on the live feed replaces
the historical backtest harness; funding-source resolution pulled forward (bundle
detection is load-bearing on a young chain, and the Alchemy PAYG upgrade unlocked the
APIs it needs); smart-wallet list deferred until the outcome dataset can actually rank
wallets. Task supervision (Next steps #4 above) is that plan's Milestone 0 — it is now
a hard prerequisite, not a standalone item.

## Follow-up: `PAPER_AUTO_MIN_SCORE` recalibrated 70 → 55 (2026-07-12)

Prompted by a spot-check observation that some sub-70-score launches were profitable
while some passed. Ran a score-vs-outcome calibration against production data from two
independent angles:

- **Real paper trades** (`positions.entry_score` → realized P&L, n=104): the 60–64
  score band had the best average P&L (+127%) and win rate (55.6%) of any band, with
  **zero** `rug_sim` closes — beating the ≥70 band (+36.4% avg, 75% win rate) on P&L
  and rug-loss count, though not win rate. The 45–54 band was the genuine bad zone
  (avg P&L as low as **-37.5%**).
- **Full outcome population** (`launches`/`scores`.peak_score → `outcomes.return_5m`,
  n=178): the 55–64 band had the highest win rate (91.7%, tied with 70–79), highest
  avg return (+362.5%, edging out 70–79's +354.6%), and **lowest rug rate** (12.5% vs
  25% for ≥70).

Both datasets independently show a dead zone at 45–54 sitting between two good bands
(55–64 and ≥70), rather than a clean monotonic score→quality relationship. The old 70
cutoff was excluding the 55–64 band even though it matched or beat ≥70 on every metric
that matters. Caveat: buckets above 64 have small n (4–12), and the outcome-population
view uses peak score (fed partly by the same swap activity that makes a token a
winner, so it's somewhat circular) — the paper-trade view is the more causal signal
since `entry_score` is the score at actual decision time.

**Change made:** `PAPER_AUTO_MIN_SCORE` lowered from 70 to 55, both in
`docker-compose.yml`'s default and in the live `/radar/prod` SSM parameter. Deployed to
the production `core` container via config-only recreate (no rebuild) — confirmed
`PAPER_AUTO_MIN_SCORE=55` inside the running container and `/health` still reporting
ingestion + outcome_tracker healthy. Next: let paper entries accumulate in the newly
opened 55–69 range and re-run this calibration with a larger sample before considering
any further threshold moves.

## Follow-up: full-population score-band re-analysis, 253 trades (2026-07-13)

Re-ran the score-band calibration against the full paper dataset as it stood after the
M4 deploy (253 positions total — up from the 104-position sample the 70→55 recalibration
above used), split by the score in effect *at entry* (`positions.entry_score` where M4
has populated it; otherwise the token's own scoring checkpoint at-or-before
`positions.opened_at`, joined per-position — not a global aggregate).

**A methodology bug was caught and fixed mid-analysis.** The first pass joined each
pre-M4 position to the *latest score ever recorded* for its token, not the score at the
checkpoint closest to entry. Since a launch's score decays after entry as buy pressure
fades, this systematically undercounted the high bands — it reported exactly **one**
70+ trade, which turned out to be wrong (there are 32). Corrected by joining to
`scores WHERE scored_at <= positions.opened_at ORDER BY scored_at DESC LIMIT 1` instead
of the unconstrained latest row. Every position had a qualifying prior score row (no
fallback-to-unscored cases). Lesson: any future ad-hoc score/position join must anchor
on entry time, not "current" state — the earlier under-sampled 70+ read was silently
wrong for a full session before this was caught.

**Corrected results:**

| Score band (at entry) | Trades | Spent (WETH) | Realized PnL (WETH) | ROI | Win rate |
| --- | --- | --- | --- | --- | --- |
| < 55 | 74 | 1.4800 | -0.2118 | -14.3% | 32.4% (24W/50L) |
| 55-64 | 124 | 2.4800 | **+0.6562** | +26.5% | 36.3% (45W/79L) |
| 65-69 | 24 | 0.4800 | -0.0480 | -10.0% | 20.8% (5W/19L) |
| 70+ | 32 | 0.6400 | **+0.1676** | +26.2% | 58.1% (18W/13L) |

Findings:

- **70+ is a genuinely good band with a real sample now (n=32, not n=1).** It wins by a
  different mechanism than 55-64: high win rate (58.1%) rather than a low win rate
  carried by rare big runners.
- **55-64 remains the largest absolute profit contributor** (+0.656 vs +0.168 WETH) but
  via the opposite mechanism — a 36.3% win rate, so it depends on its winners running far
  enough to cover ~1.8 losers each. Consistent with the reasoning behind the original
  70→55 recalibration, now on a much bigger sample (124 vs the original's small
  above-55 buckets).
- **65-69 is a genuine dead zone** (-10.0% ROI, worst win rate of any band at 20.8%,
  n=24 — large enough to not dismiss as noise). A non-monotonic gap between two
  profitable bands on either side of it; not investigated further yet (see Next steps).
- `<55` stays a net drag (-14.3% ROI), confirming the entry gate (M4's
  `paper_auto_min_score = 55`, and before it the crude pre-M4 auto-entry's own 55
  floor) is cutting in roughly the right place already.

**70+ band drawdown profile** (n=32, all closed, `scout_entry_wei` = 0.02 WETH/trade —
today's default), since this is the number that matters for sizing a real-money pilot,
not just average ROI:

- Worst peak-to-trough drawdown: **-0.0333 WETH** (~5.2% of the band's own 0.64 WETH
  total spend).
- Worst single trade: **-0.02 WETH** — a full loss on one scout (this band's floor per
  trade, since a scout never risks more than its own entry size).
- Longest losing streak: **5 consecutive losers.**
- Equity curve: peak cumulative PnL equals final cumulative PnL (+0.182 WETH) — i.e. the
  band's paper equity curve is still at its all-time high, no material pullback from a
  prior peak.

## Follow-up: live-pilot sizing proposal — 70+ score, $100 budget (2026-07-13, proposed, not yet actionable)

Prompted by the above: the idea on the table is to start live (real-money) auto
execution restricted to the 70+ band with a $100 total budget, once the system is ready
for real money. Recording the reasoning and the concrete blockers rather than treating
this as a decision already made:

**Why 70+ over 55-64 for a first live run:** a $100 bankroll cannot absorb 55-64's
profile (36.3% win rate — the account needs to survive a long losing run between
winners) as safely as 70+'s (58.1% win rate, smaller relative drawdown). This mirrors
the same conclusion reached earlier in this project (see the "$100 budget" live-testing
discussion that preceded M4): start on the band whose risk-of-ruin is lowest, even if
its average ROI is comparable rather than higher, then widen once the bankroll (or the
per-trade size) can absorb more variance.

**What's actually blocking this today — M3 does not exist yet.** Production is
`mode='paper'` with no live wallet/signer path (see "Where we are" above). Everything
in this document, including the 70+ numbers just above, is simulated fills. Milestone 3
(the executor — real transaction path, nonce/gas handling, stuck-tx replacement) is the
current work-in-progress milestone. M5 ("small-stakes
live") is the milestone this pilot actually belongs to, and it depends on M3 landing
first plus a re-confirmed promotion gate (paper PnL sane, funding resolution
live-and-separating-crowds-from-bundles).

**Today's exposure defaults are not sized for $100 and would need to change before any
real money moves**, at ETH ≈ $1,780 (2026-07-13):

| Config knob | Current default | ≈ USD | Fits a $100 budget? |
| --- | --- | --- | --- |
| `scout_entry_wei` (one trade) | 0.02 WETH | ~$36 | No — over a third of the whole bankroll in a single scout, and the 70+ band's own worst-single-trade is a full loss on that size |
| `max_concurrent_positions` × scout size | 4 × 0.02 WETH | ~$142 | No — exceeds $100 even before counting confirmation adds |
| `per_token_max_wei` | 0.1 WETH | ~$178 | No |
| `max_total_at_risk_wei` | 0.5 WETH | ~$890 | No |
| `daily_loss_breaker_wei` | 0.2 WETH | ~$356 | No |

All five would need to be scaled down together (not just `scout_entry_wei` in
isolation, or `max_concurrent_positions` alone could still exceed the budget) before a
real $100 wallet could run this safely. Also not yet accounted for: paper fills have no
gas cost, but a live scout at a much smaller size (a rough back-of-envelope: keeping
scout risk at 5-10% of bankroll implies ~$5-10/trade, roughly 6-8x smaller than today's
0.02 WETH default) makes real gas cost a much bigger fraction of each trade's economics
than it is at the current paper size — this needs real numbers from M3 (actual gas
quotes on real sends), not a guess, before picking a final size.

**Not yet done, tracked here so it isn't lost:** no config has been changed and no
pilot has started. This section records the reasoning and the blockers list above;
turning it into an actual go-live decision needs M3 to exist, the exposure defaults
above to be re-derived for a $100 envelope specifically (not just scaled by a rough
multiplier), and a fresh promotion-gate check against M4's own (not the pre-M4 crude
auto-entry's) burn-in data — see the plan's decision 9.

## Follow-up: exposure defaults re-derived for $100 with real gas numbers; promotion-gate re-check (2026-07-13)

M3 landed and was live-validated the same day (a real dust round-trip on a fresh
launch — buy tx `0x3e5a55...`, sell tx `0x9a0a27...` — which also caught and fixed a
fee-on-transfer bug: live sells now cap at the swapper's real on-chain balance instead
of the buy's pre-send mark estimate, in both the manual CLI and `manager.rs`'s live
path). That unblocks the two open items from the follow-up above.

**Gas is not a binding constraint.** Real observed round-trip cost: buy `6.26e-6`
WETH + sell `5.50e-6` WETH ≈ **1.175e-5 WETH (~$0.021 at ETH≈$1,780)**. Against a ~$5
scout that's 0.4% — negligible. The earlier concern ("gas could be a much bigger
fraction of a smaller trade's economics") is resolved: it isn't. Risk-of-ruin (loss
variance), not gas drag, is the only real constraint on sizing.

**Re-derived exposure defaults** (ETH≈$1,780, $100 ≈ 0.0562 WETH total bankroll).
`confirm_add_wei` — a second knob for the one-shot confirmation-add size, missed by
the first pass above — also needed resizing; it defaulted to 0.02 WETH same as the
old scout size.

| Config knob | Old default | ≈USD (old) | Proposed | ≈USD (new) | Rationale |
| --- | --- | --- | --- | --- | --- |
| `scout_entry_wei` | 0.02 WETH | ~$36 | **0.003 WETH** | ~$5.34 | ~5.3% of bankroll/scout, low end of the earlier 5-10% target |
| `confirm_add_wei` | 0.02 WETH | ~$36 | **0.003 WETH** | ~$5.34 | matched to the new scout size so "at most one add" still means 2x, not 20x |
| `per_token_max_wei` | 0.1 WETH | ~$178 | **0.006 WETH** | ~$10.68 | exactly scout+add — reinforces the app-level "add fires at most once" logic rather than a separately-tuned looser cap |
| `max_concurrent_positions` | 4 | — | **4 (unchanged)** | — | not itself a $ risk knob; `max_total_at_risk_wei` is the actual ceiling regardless of concurrency count |
| `max_total_at_risk_wei` | 0.5 WETH | ~$890 | **0.02 WETH** | ~$35.6 | just under the theoretical worst case of 4 fully-added positions (0.024 WETH), so it's the binding constraint in practice |
| `daily_loss_breaker_wei` | 0.2 WETH | ~$356 | **0.015 WETH** | ~$26.7 | = 5 × new scout size, anchored to the 70+ band's *observed* worst losing streak (5 in a row, from the 253-trade re-analysis above) |

Leaves ~65% of the $100 bankroll in reserve at any moment (max simultaneous exposure
~35.6%) — deliberately conservative for a first live run, consistent with "start on
the lowest risk-of-ruin band, widen later" above. Not yet written into any `.env` /
SSM parameter / docker-compose default; still config-on-paper until applied.

**Promotion-gate re-check, queried directly against production (execution-plan
decision 9's deferred item):**

- **Gate A — paper PnL sane on M4's *own* entry logic** (not the pre-M4 crude
  auto-entry the earlier 104- and 253-trade analyses actually measured): 29 M4-native
  positions, all closed, spanning **~4.3 hours** (09:36–13:52 UTC) — +0.293 WETH
  realized on 0.60 WETH spent (**+48.9% ROI**), 69.0% win rate (20W/9L). The numbers
  are strong, but decision 9 explicitly called for **a week** of M4-native history
  before trusting it for an M5 decision; 4.3 hours is roughly 1/40th of that. **Fails
  on recency, not on quality.**
- **Gate B — funding resolution live *and* separating crowds from bundles**: 30/30
  M4-native entries have `entry_funding_sources` populated (avg 2.87; 36.7% sitting at
  exactly 0; only 6.7% meet the original spec's 12+ bar) — technically "live," but
  bucketing closed positions by funding-source count shows **no separation in the
  expected direction**: the 0-funding-sources bucket has the *highest* win rate
  (81.8%) of any bucket in this sample. Too little, too noisy data to affirm the
  property the gate asks for either way. **Fails — insufficient evidence.**

**Verdict as queried: neither gate passes today** — not because anything looks
broken (quite the opposite), but because M4 has only a few hours of native history
against decision 9's one-week bar, and funding diversity hasn't yet demonstrated the
expected discriminating signal in that small a sample.

**Operator decision (2026-07-13): proceed to M5 anyway, gate A's recency bar not
met.** Recorded transparently, same spirit as decision 9's own "compressed to zero,
operator call, not evidence-driven" entry. Mitigations, not a dismissal of the risk:
M5's own checklist already requires `confirm` mode first (every entry hand-approved
before `auto`) — with a human approving every early trade, the cost of Gate A's thin
sample is a badly-timed proposal getting hand-rejected, not an unsupervised loss; and
the re-derived sizes above cap the worst case at a few dollars per trade regardless.
Circuit breakers (`daily_loss_breaker_wei`, `max_total_at_risk_wei`) stay armed from
the first live trade, not deferred. Funding-source diversity remains a recorded
signal, not a gate on individual entries, matching decision 7. Next: keep collecting
M4-native data and re-run this exact query in ~a week per decision 9's original
intent, even though the go-live decision didn't wait for it.

**M5 deployed to production, live in `confirm` mode (2026-07-13).** Not just planned —
actually shipped: `docker-compose.yml`'s `core` service now takes `HOT_WALLET_KEY`/
`SWAPPER_ADDRESS` (fail loudly if unset) plus the five re-derived `*_WEI` knobs from
the table above; all seven pushed to AWS SSM (`/radar/prod/*`, `SecureString`); the
box pulled the M3+M5 code and rebuilt (`deploy.sh`) with zero crash-loop — the
required-secret check passing on boot is itself a live confirmation the key parses
correctly. `PAPER_AUTO_MIN_SCORE` (the same threshold `decide_entry` reads for every
mode) raised production-wide from 55 to **70**, matching the 70+ band's own
risk/reward profile from the 253-trade analysis. Production `control` row flipped
`paper` → **`confirm`** via `POST /control/mode`. Balances double-checked directly
on-chain post-deploy against the exact wallet/swapper used in the M3 dust-round-trip
validation — identical, confirming this is the same account, not a fresh
misconfigured one.

**Deliberate scope for this first live run: `confirm` mode only, for a small number
of trades (operator target: 3-5), not `auto` yet.** Raised directly by the operator:
a human tapping Telegram's Approve/Reject buttons costs real latency (up to the full
`entry_max_age_secs`=600s before a stale proposal auto-rejects) against a strategy
whose edge is partly about speed. The resolution reached: `confirm` isn't meant as an
ongoing per-trade gate here — it's a short, bounded mechanical check (does the live
send/receipt/gas-accounting path behave correctly on a real automated signal, not
just the manual dust-trade CLI) before removing the human step and switching to
`auto`. The financial downside either way is already bounded by
`max_total_at_risk_wei`/`daily_loss_breaker_wei`, which are armed regardless of mode.
Next: watch Telegram for the first live entry proposals, approve/reject through the
first handful of trades, then flip to `auto` via `POST /control/mode {"mode":"auto"}`
once the mechanics look clean.

**Critical fix (2026-07-13): the first "live" trade wasn't live.** While extending
the dashboard to show live positions (see below), traced the first approved Telegram
proposal (`pending_entries` id 1) to `positions` id 292 — `mode = 'paper'`, closed
seconds later via the paper rug-liquidity sim. Root cause: `execution::live_enter`
(the real on-chain send path, working correctly since M3) was never called from
either automated entry path — `server::approve_entry` (confirm-mode approval) and
`pipeline::run`'s auto-entry branch both hard-called `paper_enter` regardless of
`ExecMode`. `live_enter` was only reachable via the manual `/control/live-enter`
endpoint; every dust-trade validation earlier was live only because it bypassed this
layer entirely. Net effect: **no automated or approved entry had sent a real
transaction since M5 "went live"** — the wallet/swapper being funded and `confirm`
mode being active gave the appearance of a live pilot with nothing actually at risk.
Fixed: `approve_entry` now requires a configured wallet (refusing cleanly, without
claiming the pending row, if absent) and calls `live_enter`; the pipeline's `auto`
branch does the same, skipping (loudly, via `tracing::error`) instead of silently
paper-trading when no wallet is configured. `paper` mode is unchanged. Deployed to
production and verified healthy (`/health` ok, `/control` still `confirm`/not
killed, post-restart). Next live entry proposal approved through Telegram will be
the actual first real trade.

**Dashboard now reflects live trades (2026-07-13).** `terminal/`'s position table
previously hard-filtered to `mode = 'paper'` (predates M3), so live positions were
invisible by construction — a contributing reason the paper-vs-live mixup above went
unnoticed until queried directly. `lib/db.ts`'s `tradingActivity()` (renamed from
`paperBurnIn()`) now returns both modes with per-mode stats and gas-adjusted PnL for
live rows; the dashboard shows a Paper/Live badge per position plus the current
control mode/kill state. This was shipped as an immediate, narrow slice ahead of the
fuller dashboard/Telegram admin surface (core API
auth, wallet-balance + trade-history endpoints, write actions from the dashboard,
expanded Telegram commands). That fuller surface was not implemented in this pass.

## Investigation: `rug_liquidity` false-positive on position #293 (2026-07-13)

Operator flagged position #293 (`0x8d6f...7b20`, paper mode) as suspicious: opened
15:07:20, peaked +54.5% (5.61e-8 → 8.66e-8 WETH/token), then force-closed 3m11s later
at `rug_liquidity` for essentially flat (+0.0000 WETH) — and the token kept climbing
afterward per the score checkpoints. Followed the systematic-debugging process (root
cause from on-chain evidence, not a guess) before touching anything.

**Mechanism as coded** (`core/src/execution/manager.rs`): every `RUG_CHECK_INTERVAL`
(3s) tick, `chain::pool_weth_balance` reads `WETH.balanceOf(pool)`. If the new reading
is `>20%` below the previous one (`LIQUIDITY_DROP_REJECT_PCT`), `liquidity_dropped =
true` and `decide_exit` fires an immediate `SellAll { reason: "rug_liquidity" }` —
bypassing stop-loss, TP ladder, and trailing stop entirely.

**What actually happened on-chain**, reconstructed via `eth_getLogs`/`eth_call` against
the pool (`0x30546dc8...fbfff`) at the exact block heights spanning the position's
open→close window:

- A single sender (`0x8876...0904`, a 49KB contract — a router, not a wallet) fired
  **29 sequential sell swaps in ~3 seconds** (blocks 8764404–8764422), all proceeds to
  one recipient (`0xf307c...22a8`) — one actor cashing out ~5.79 WETH.
- Pool WETH balance dropped 19.2 → 13.6 WETH (**-28%** in one tick) and *stayed* there
  (no snap-back over the following 30s) — this wasn't transient noise, the depth
  reduction was real and sustained.
- **Zero `Burn`/`Mint`/`Collect` events fired in that window or the surrounding
  minutes** — confirmed by fetching every log the pool emitted, not just `Swap`s. No
  liquidity was actually removed. This was a large organic sell, not a rug pull.
- Price at the moment of the forced exit was **~1.01x entry** (decoded from the swaps'
  own `sqrtPriceX96`) — nowhere near the 40%-below-entry stop-loss floor, and
  `rug_sim_failed` (the actual "can we still sell?" check) stayed green throughout.
- The next score checkpoint (15:11:42, after our exit) showed buyers still climbing
  (237→298) and buy/sell ratio still >1 — the pool absorbed the dump and kept trading
  normally, consistent with the operator's observation that price kept rising.

**Root cause:** a raw pool-WETH-balance-delta is not a rug signal — it's identical
whether liquidity was actually removed (`Burn`) or a single large holder sold fast into
a thin pool. The check has no way to tell those apart, and in this case it was
unambiguously the latter. It also duplicates work the price-based exits already do
correctly (stop-loss/trailing-stop exist specifically for sell-pressure-driven price
moves) while additionally short-circuiting them.

**Status: root cause confirmed and written up; fix not yet chosen.** Presented the
operator three options — (a) replace the balance-delta heuristic with real `Burn`-event
detection on the pool (precise, no false positives from swaps, reuses the existing
`chain::swaps::stream_pool_swaps`/`subscribe_logs` pattern), (b) keep the balance check
but require corroboration (e.g. only fire alongside `rug_sim_failed`, or raise the
threshold and require 2 consecutive ticks), or (c) leave as-is. No selection made yet —
next step before changing any live exit logic is to get that decision.
