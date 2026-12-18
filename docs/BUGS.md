# Live Execution Bugs (M5)

Last updated: 2026-07-27. Covers the exit-path bugs found during M5's first live trades,
plus the V4 detection/resolution bugs found on 2026-07-27 (#7-#10) — distinct from `docs/TOFIX.md`
(Phase 1/2 ingestion, scoring, outcomes). Same format: each entry has severity, evidence,
root cause, and fix status.

---

## 1. `rug_liquidity` false-positives on organic sell pressure, not just real rug pulls

**Severity:** High — force-exits winning positions early on ordinary volatility, with no
way to tell a real LP-pull apart from a large sell.

**Status: FIXED (2026-07-13).** Replaced the WETH-only balance delta with a **dual-balance
discriminator**: the rug check now reads BOTH the pool's WETH balance and its meme-token
balance each tick and only flags `liquidity_dropped` when *both* fall past
`LIQUIDITY_DROP_REJECT_PCT` together. A real LP removal drains both reserves; a large
organic sell drops WETH but *raises* the pool's token balance (tokens flow in), so it no
longer trips. Sell-pressure price moves are left to the stop-loss / trailing stop, as
intended. See `chain::pool_token_balance`, `manager::dropped_past_threshold`, and the
`liquidity_pull_needs_both_reserves_to_co_drop` test. (Chosen over `Burn`-event parsing:
same false-positive elimination, but self-verifying and no fragile hardcoded topic.)

**What was happening:** position #293 (`0x8d6f...7b20`, paper) opened 15:07:20, peaked
+54.5%, then force-closed 3m11s later at `rug_liquidity` for ~flat (+0.0000 WETH). The
token kept climbing afterward per the score checkpoints.

**Mechanism as coded** (`core/src/execution/manager.rs`): every `RUG_CHECK_INTERVAL` (3s),
`chain::pool_weth_balance` reads `WETH.balanceOf(pool)`. If the new reading is `>20%`
below the previous one (`LIQUIDITY_DROP_REJECT_PCT`), `decide_exit` fires an immediate
`SellAll { reason: "rug_liquidity" }` — ahead of stop-loss, TP ladder, and trailing stop.

**Evidence, reconstructed via `eth_getLogs`/`eth_call` against the pool
(`0x30546dc8...fbfff`) at the exact blocks spanning the position's life:**
- One sender (`0x8876...0904`, a 49KB router contract) fired 29 sequential sell swaps in
  ~3 seconds, all proceeds to one recipient (`0xf307c...22a8`) — one actor cashing out
  ~5.79 WETH.
- Pool WETH balance dropped 19.2 → 13.6 WETH (**-28%** in one tick) and stayed there — real,
  sustained, not transient noise.
- **Zero `Burn`/`Mint`/`Collect` events** anywhere in the window or surrounding minutes —
  confirmed by fetching every log the pool emitted, not just `Swap`s. No liquidity was
  actually removed.
- Price at the forced exit was **~1.01x entry** (decoded from the swaps' own
  `sqrtPriceX96`) — nowhere near the 40%-below-entry stop-loss floor, and `rug_sim_failed`
  (the actual "can we still sell?" check) stayed green throughout.
- The next score checkpoint (15:11:42, after the exit) showed buyers still climbing
  (237→298) and buy/sell ratio still >1 — the pool absorbed the dump and kept trading
  normally.

**Root cause:** a raw pool-WETH-balance delta can't distinguish "LP removed" from "one
large holder sold fast into a thin pool" — they look identical. It also duplicates work
the price-based exits already do correctly (stop-loss/trailing-stop exist specifically for
sell-pressure-driven price moves) while short-circuiting them.

**Fix options presented, none chosen yet:**
- **(Recommended)** Replace it with real `Burn`-event detection on the pool — reuses the
  existing `chain::swaps::stream_pool_swaps`/`subscribe_logs` pattern, zero false positives
  from ordinary swaps. Let stop-loss/trailing-stop keep handling sell-pressure price moves.
- Keep the balance-delta check but require corroboration (e.g. only fire alongside
  `rug_sim_failed`, or raise the threshold + require 2 consecutive ticks).
- Simplest stopgap: just raise `LIQUIDITY_DROP_REJECT_PCT` (20% → 40-50%) with no
  structural change.

---

## 2. A total-liquidity-pull rug can never actually close — fixed exit slippage floor + dead escalation ladder

**Severity:** Critical — a genuinely rugged live position gets stuck retrying an exit
forever, spamming Telegram, with no automatic path to closing.

**Status: FIXED (2026-07-13).** The escalating ladder is now wired and the incident
mitigation can be reverted.

**What was happening:** position #294 (`0x4c6751...487b9`, **live**, real 0.003 WETH)
opened 15:24:20, peaked +65.5%, then correctly detected a real rug — but instead of
closing, retried the exit every ~2.5s continuously for 20+ minutes, each attempt
reverting identically, triggering repeated Telegram alerts the whole time.

**On-chain confirmation this was a real rug (unlike #293):** pool
`0x764bfe3e...275c38` was down to **14 wei of WETH** (effectively zero) with **zero
events of any kind — not even a `Swap`** — in the ~5 minutes surrounding the check. The
market for this token was dead.

**Why the exit never completed:** every sell attempt reverted with the same 4-byte
selector, `0x7dd37f70`. Decoded via `cast sig` against `validation/src/RadarSwapper.sol`'s
custom errors — it's **our own contract's `Slippage()` guard**, not a pool/token-side
block:
```
NotOwner()    -> 0x30cd7471
BadCallback() -> 0x6c25f7f8
Slippage()    -> 0x7dd37f70   <-- match
ZeroAddress() -> 0xd92e233d
```
`execute_sell` (`core/src/execution/executor.rs`) reads a fresh price right before
sending, computes an expected payout, and applies a single fixed `cfg.max_slippage_bps`
(default 2500 = 25%) tolerance. With the pool this drained, the actual payout is
essentially zero — no realistic fixed percentage of a "fresh" mark (already stale by
send time) covers that, so it reverts every time, forever. `nonce` stayed at 8 across
dozens of attempts, confirming nothing was ever actually broadcast/mined — no gas was
being burned, but the position could also never resolve on its own.

**A second latent bug this exposed:** `config.rs` defines
`exit_slippage_ladder_bps: [300, 1000, 2500]`, clearly intended to progressively widen
slippage tolerance on repeated exit failures — but it's **dead code**, never read
anywhere outside `config.rs`'s own definition. The escalation mechanism that should have
handled exactly this case was never wired up.

**Incident response applied (temporary, not the real fix):**
- Added `MAX_SLIPPAGE_BPS` as a proper docker-compose/SSM-tunable env var (previously not
  wired into `docker-compose.yml` at all, just a hardcoded-default Rust field) —
  `docker-compose.yml`, commit `2d090bc`.
- Bumped `/radar/prod/MAX_SLIPPAGE_BPS` to `9900` (99%) via SSM and redeployed.
- On the redeploy's boot recovery, position #294 was reconciled and closed — see #3 below
  for exactly how (`recon_missing_balance`, not a completed sell).
- **`MAX_SLIPPAGE_BPS` is still 9900 in production.** This is deliberately loose — fine for
  now since nothing is currently open, but must be reverted to something sane (2500, or
  better, a properly-escalating ladder) before it's live again for a real exit, or a
  normal (non-rug) sell could execute at a terrible price with no real protection.

**Real fix, shipped:**
- `execute_sell` now walks `exit_slippage_ladder_bps` (default extended to
  `[300, 1000, 2500, 10000]`), widening on each `Slippage()` revert — detected via its
  `0x7dd37f70` selector (`looks_like_slippage_revert`) — and returning on the first rung
  that fills. The final `10000`-bps rung is `min_out = 0` ("accept any output"), so a
  drained-pool rug whose stale mark still implies a large expected payout can always dump
  out instead of reverting forever. A non-`Slippage` failure (transient RPC, or a honeypot
  that reverts the transfer) still surfaces as `Err` for a next-tick retry.
- Bounded give-up in the manager: if a full exit keeps failing for `EXIT_GIVEUP_SECS`
  (120s) straight — even at the widest rung (the honeypot case) — the position is marked
  closed-dirty (`exit_unsellable`) instead of retrying forever; tokens stay in the swapper,
  recoverable via `sweepToken`. The rug alert now fires **once** per position, not every
  retry tick, ending the Telegram spam.
- `MAX_SLIPPAGE_BPS` now governs BUYS only; sells use the ladder. So the loose 9900 prod
  value is no longer needed for exits.

**Remaining operator action:** revert `/radar/prod/MAX_SLIPPAGE_BPS` from `9900` back to
`2500` in SSM — it now only affects buys, which must not accept 99% slippage.

---

## 3. Boot-time reconciliation's 1% tolerance is too tight for taxed tokens — can fabricate a 100% loss on a healthy position

**Severity:** High (latent) — didn't change the outcome this time (see below), but is a
real risk for any restart during a live position in a token with normal transfer tax.

**Status: FIXED (2026-07-13).** The recon tolerance is now configurable via
`recon_tolerance_bps` (default `500` = 5%, up from the hardcoded 1%), passed into
`classify_recon`, so a normal fee-on-transfer gap reads as `Match` while a genuinely-gone
balance still trips `MissingBalance` (see the `fee_on_transfer_gap_is_a_match...` and
`a_real_missing_balance_still_trips...` tests). Additionally, because the `MissingBalance`
verdict is destructive (closes at a recorded 100% loss), `reconcile` now takes a **second
balance read** after a 3s pause and only keeps the verdict if it still holds — a single
borderline/stale sample can no longer fabricate a loss on a healthy position.

**What was happening:** the redeploy in #2 restarted `core`, which runs boot recovery
(`execution::mod.rs::recover_open_positions`) for every still-open position. For #294,
this logged:
```
ERROR RECONCILE ALERT: swapper holds far fewer tokens than position record expects;
marking position closed-dirty, NOT resuming a manager (nothing left to manage)
position=294 token=0x4c6751492c881e451bfc85920984113665a487b9 expected=2058376.31986019
```
and closed the position with `close_reason='recon_missing_balance'`, `weth_out=0` — a
recorded total loss.

**But the tokens weren't actually missing.** Direct `balanceOf` check against the swapper
right after: **2,036,672.18** tokens on-chain vs **2,058,376.32** expected — the swapper
was still holding **98.95%** of the position's tokens. That's an ordinary
fee-on-transfer/tax gap (the same class of thing already handled elsewhere in this
codebase — see `cap_to_onchain_balance`'s doc comment), not lost custody.

**Root cause:** `classify_recon` (`core/src/execution/mod.rs`) uses a flat 1% tolerance:
```rust
let tol = (expected_tokens.max(onchain_tokens)) * 0.01; // 1%
```
This position's real gap was ~1.05% — just barely over the 1% line, enough to flip the
verdict from `Match` to `MissingBalance` and force-close the position with a fabricated
`weth_out=0`, even though the tokens were legitimately still there and (market conditions
aside) sellable.

**Update (2026-07-13, later same day) — the tokens were NOT worthless.** The "14 wei of
WETH" note below was wrong (or the pool had since recovered liquidity — either way, don't
trust a stale liquidity snapshot without re-checking). Live-dashboard follow-up on the
first day of `confirm`-mode trading surfaced #294 again showing `-0.0030 WETH` (a
recorded 100% loss). Re-checking on-chain: `IERC20.balanceOf(swapper)` for
`0x4c6751...87b9` still returned **2,036,672.18** tokens, and `POST /chain/prices`
(the new dashboard endpoint) priced the pool at a perfectly normal **2.41e-9 WETH/token**
— real, live liquidity, not a dead pool. Recovered them for real with the `sell_dust` CLI:
tx
[`0x73c7da1c...c739c9d`](https://etherscan.io/tx/0x73c7da1cfa7ef482b6b21887ff0d11c5f93b5ad00735385fc87b867ddc739c9d)
sold 2,034,635.51 tokens (99.9% of the on-chain balance) for **0.004907609 WETH** —
i.e. this "-0.0030 WETH loss" was actually a **+64% winner** the whole time, just sitting
unswept because the false `MissingBalance` verdict never even tried a real exit.
`positions.weth_out`/`close_reason` for #294 were corrected in the DB to match (the
recovery sell itself is logged as a follow-up `orders` row). Original (now superseded)
note preserved below for the record:

**Why it didn't matter this time (superseded, see above):** the pool itself was down to 14
wei of WETH (see #2) — those 2.04M tokens are worthless regardless of custody, so
`weth_out=0` happens to be the correct number here by coincidence, not because the
reconciliation logic reasoned about it correctly.

**Why it matters going forward:** if `core` restarts while a *healthy* live position is
open in any token with >1% transfer tax (common), boot recovery would misclassify it as
`MissingBalance`, permanently close it recording a 100% loss, and never attempt a real
exit — silently destroying a position that was fine. The 1% tolerance needs to be either
widened (e.g. match `cap_to_onchain_balance`'s already-accepted ~0.1-1% fee-on-transfer
margin, or make it configurable) or the `MissingBalance` verdict needs to trigger one
extra confirmation (e.g. a second read a few seconds later) before giving up, rather than
closing on a single borderline sample.

---

## 4. Entry-time safety verdict can go stale before the live buy actually fires

**Severity:** Medium — real capital can go into a token that's since become unsellable,
in a failure mode paper trading structurally cannot see (paper never sends a real swap).

**Status: FIXED (2026-07-13).** Added `execution::fresh_entry_check`, called from
`live_enter` immediately before `execute_buy` — a fresh, zero-age re-check of
(a) pool WETH liquidity vs `min_liq_wei` and (b) the exact same `simulate_round_trip`
honeypot round-trip the gate and `outcomes::evaluate_token` already run, just re-run at
the moment capital is about to move rather than trusted from the original gate snapshot.
Rejects the entry (`PaperEnterError::LiquidityDried` / `NotSellable`, surfaced as
`400 Bad Request` from the HTTP routes) instead of buying blind.

**Evidence prompting this:** reviewing the first day of live `confirm`-mode trades (5
closes, all losses on the dashboard), 3 of 5 turned out to be execution-layer failures
rather than real market losses:
- **#294** — false-positive `recon_missing_balance` from bug #3 above (pre-fix; see the
  correction note there). Recovered.
- **#296** — `exit_unsellable`: bought fine (order recorded), but every sell attempt
  reverted for 120s straight even at the ladder's 10000bps "accept anything" rung, so the
  bounded give-up (bug #2) correctly bailed rather than looping forever. The gate's own
  sim had priced this token as nearly frictionless (`haircut_bps=1`) — whatever made it
  unsellable happened *after* the gate decided, not because the gate missed something
  static in the bytecode.
- **#298** — genuine same-session rug: bought fine, but `balanceOf(swapper)` reads 0 both
  now and at the boot-reconciliation close 13 minutes later. Liquidity was pulled between
  buy and exit; no pre-buy check could have prevented this one specifically, but it's the
  same *class* of staleness gap.

**Root cause / why the gap exists:** the safety gate's honeypot simulation runs once, at
launch detection. The M4 entry engine then waits through scoring checkpoints at
30/30/60/180s after launch before an entry signal can even fire, and `confirm` mode adds
an *unbounded* human-approval delay on top of that (`server::approve_entry` calls
`live_enter` only once a human taps approve — could be minutes later). A token that
looked clean at gate time can have its liquidity pulled, or turn out unsellable, well
before the actual buy.

**What this does not fix:** rugs that happen *between* the fresh check and the buy tx
landing (a few seconds, not minutes) — see #298 above — and rugs that happen *after* the
buy (bug #2's give-up logic is the backstop for that). This closes the multi-minute gap,
not every gap.

---

## 5. Selective allowance-bypass claw-back template drains the swapper seconds after a clean buy/sell sim

**Severity:** Critical — real capital enters, the token is confirmed sellable by simulation
at buy time, and then a third-party wallet unilaterally moves the swapper's exact balance
out a few seconds to a few minutes later. This is not a liquidity pull (pool trading
continues normally for everyone else) and not a selector the existing bytecode screen
recognized.

**Status: FIXED (2026-07-14).** `safety::bytecode::classify_bytecode` now also strips the
Solidity CBOR metadata trailer from the runtime bytecode and SHA-256-fingerprints the
remaining executable, rejecting an exact match against `KNOWN_CLAWBACK_FINGERPRINTS` with
reason `known claw-back bytecode family` — before the sim ever runs, at zero added RPC
cost since `pre_sim_check` already has the runtime bytecode in hand. Stripping metadata
(rather than hashing the raw deployed bytecode) means every redeploy of the same template
with different constructor args or a different solc/IPFS build still matches.

Boot reconciliation's `MissingBalance` path (the failure this template produces) now also
logs the vanished token's fingerprint via `execution::log_unknown_clawback_fingerprint`,
so a *new* claw-back template shows up as a loggable fingerprint the next time it happens,
without adding any RPC cost to the common (non-failure) path.

**Evidence:** positions #376, #390, #394, #429, and #433 all closed `recon_missing_balance`
or `exit_unsellable` within 20 minutes of a clean buy. Tracing on-chain `Transfer` events
for each token showed an identical pattern:
- The swapper received the exact bought amount from the pool, matching the recorded fill.
- Between 3 seconds and ~14 minutes later, an unrelated wallet called an unrelated,
  attacker-owned contract, which moved the swapper's *entire* token balance (the exact
  same amount, to the wei) to a third address — with no transaction from our wallet, no
  approval ever granted, and pool trading continuing normally for other holders throughout.
- All five tokens' deployed bytecode is byte-identical (5048 bytes) except for the
  trailing CBOR metadata (compiler build hash); the shared executable is a standard-looking
  OpenZeppelin-style ERC-20 (only `transfer`/`transferFrom`/`approve`/etc. selectors,
  nothing matching any entry in the existing `DANGEROUS` selector list) that additionally
  grants one privileged address an allowance bypass, letting it move any holder's balance
  without approval.

**Why `fresh_entry_check` (bug #4's fix) didn't catch this:** the round-trip simulation
buys and sells atomically inside the same simulated block, so it necessarily finishes
before the attacker's separate, later transaction exists. No atomic pre-buy simulation can
predict a distinct future transaction from a third party; only a static/behavioral
signature on the contract itself (this fix) or a rewrite of the entry-time bytecode screen
can pre-empt it.

**What this does not fix:** a *new* claw-back template with different executable bytecode
(a genuine zero-day variant) still passes the static screen and the atomic sim exactly like
this one did, until it's observed once, fingerprinted via the new diagnostic log, and added
to `KNOWN_CLAWBACK_FINGERPRINTS`. This is a known-family blocklist, not a general detector
for this exploit class.

---

## 6. Sell proceeds recorded from the pre-send mark estimate, not actual WETH received — fabricated PnL, hid real losses

**Severity:** Critical — corrupted realized PnL. The dashboard reported ~+0.098 WETH
(~$184) realized while the wallet was ~breakeven; ~0.095 WETH of "profit" never existed.

**Status: FIXED (2026-07-14).** `execute_sell` now records the WETH the swapper ACTUALLY
received, parsed from the sell tx's WETH `Transfer(pool → swapper)` log
(`erc20_credited` / `transfer_credit` in `core/src/execution/executor.rs`), instead of
`expected_weth = tokens × pre_send_mark`. The contract enforces `wethOut >= min_weth`, so
a log-parse under-read is floored at `min_weth`: a protected rung (`min_weth > 0`) can never
fabricate a loss, while the widest give-up rung (`min_weth == 0`) correctly books a
drained-pool rug at its true ~zero proceeds. `execute_buy` got the same treatment for
recorded `tokens` (floored at `min_tokens`).

**What was happening:** the widest exit-ladder rung uses `min_out = 0` (accept anything) so
a genuinely rugged position can close instead of reverting forever (see #2). But `Fill.weth`
was then set to `expected_weth` — tokens valued at the pool mark read *before* the sell.
On a drained pool the sell succeeds transferring ~nothing, yet the full stale-price estimate
was booked as proceeds. Every `rug_liquidity` / `rug_sim` exit therefore recorded a fake
recovery instead of the real loss.

**Evidence (on-chain, position #513, `rug_liquidity`):** three sells — two at the 1000bps
rung recorded 0.001532 / 0.001807 WETH vs 0.001527 / 0.001802 actually received (correct,
`min_out` protected); the final 10000bps sell recorded **0.006611 WETH but transferred
0.000000** (tx succeeded, pool drained). True result ≈ +0.0003 WETH, not the +0.0069 shown.
Across all 42 live sells that filled at the widest rung: **recorded 0.10192 WETH, actually
received 0.00648 WETH — 0.09544 WETH phantom, 38 of 42 received exactly zero.**

**Backfill:** `deploy/backfill-sell-proceeds.py` recomputes `orders.weth_amount` /
`positions.weth_out` for every live sell from its on-chain Transfer logs (idempotent,
dry-run by default), correcting the historical books.

---

## 7. V4 `PoolKey` on-demand fallback searched exactly one block — a guaranteed no-op, not a slow path

**Severity:** Medium, and **not a live blocker** — V4 has no live entry
path at all (Work Package C1-C4 unbuilt, and migration `0029` added a DB
`CHECK` that rejects `mode='live' AND route_venue='v4'` outright). Scoped
entirely to V4 paper visibility/telemetry accuracy. Would have become a
real blocker for C1 (route resolver).

**Status: FIXED (2026-07-27).** `pool_key::fetch_pool_key` now sets an
explicit `fromBlock = earliest` / `toBlock = latest`, extracted into
`initialize_filter` so the block range is unit-testable
(`initialize_filter_spans_genesis_to_latest`) rather than invisible at the
call site. `resolve::ensure_v4_pool_key` re-resolves key-less V4 routes on
Tier 0/1b hits (bounded to `MAX_POOL_KEY_FETCH_ATTEMPTS` = 3 RPC attempts
per pool per process), and `deploy/backfill-v4-pool-keys.py` eagerly warms
`v4_pools` for pools already referenced by a stored route.

**The original diagnosis below was wrong on both the root cause and the
fix, and is corrected here rather than deleted** — it was reasoned from
code plus a misread symptom instead of from a measurement, and the fix it
prescribed would not have worked.

### What was actually wrong

`eth_getLogs` defaults **both** `fromBlock` and `toBlock` to `latest`. The
filter omitted both:

```rust
let filter = Filter::new()
    .address(pool_manager)
    .event_signature(INITIALIZE_TOPIC0)
    .topic1(pool_id);
```

so it searched **exactly one block** — the chain head — for a specific
pool's `Initialize` event. It could only ever succeed if the pool happened
to be initialized in the very block being queried. This is not a
provider-specific behaviour and not a degradation: it is a 0% success rate
by construction.

**Measured against the production RPC, 2026-07-27** (18 leader-traded pool
ids from `venue_registry`):

| Filter | Pools resolved |
|---|---|
| As shipped (no block range) | **0 of 18** |
| Identical filter + explicit `fromBlock`/`toBlock` | **18 of 18**, ~1.7s each |

Corroborating evidence from prod: `v4_pools` held 4,535 rows (the indexer
is healthy), its earliest row was block 20130604 — the head at the
indexer's first boot — and both V4 `PoolKey`s that had ever resolved were
for pools initialized *after* that. Every key that ever resolved came from
the indexer pre-warm; the on-demand fallback had never once succeeded.

### Why the previously-recommended fix would not have worked

The original entry blamed `docs/DEPLOYMENT.md`'s documented Alchemy
`eth_getLogs` range cap and prescribed "a fixed number of blocks back from
the triggering trade's own block, chunked the same way
`venues::indexer::backfill` already chunks." Both halves are wrong:

- **The provider has no problem with the query.** A full-history filter
  pinned to one pool via `topics[1]` returns its single log in ~1.7s. The
  documented cap bites on wide, weakly-filtered scans, not on this.
- **A bounded window near the trade would still miss almost everything.**
  Pools are routinely initialized long before a leader trades them —
  observed init blocks include 1,790,908, 4,429,344 and 9,716,418 against
  a 20.6M head. Reaching block 1.79M in 5,000-block chunks is ~3,700
  `eth_getLogs` calls for one pool. Chunking is the right pattern for the
  indexer's wide historical sweeps and the wrong one here.

### The compounding half of the bug was real

This part of the original diagnosis held up. `resolve_route` checks the
in-process cache (Tier 0) and the persisted `venue_registry` (Tier 1b)
*before* receipt extraction (Tier 2), and `resolve_v4_pool_key` was only
called from Tier 2. A route persisted key-less on first sighting was
therefore permanently stuck: every later trade on that token — scale-in
buys and the eventual sell — replayed the same key-less route, with no
path back to resolution even once the indexer had warmed the key.
**Measured: 20 of 22 V4 tokens in production were in this state.** Fixing
the filter alone would have left all of them stranded, which is why
`ensure_v4_pool_key` and the backfill script are part of this fix.

### Lesson

The symptom that triggered the original investigation — "`route_confidence
= verified` but empty `leader_trades.route_json`" — did not mean what it
was taken to mean. `route_json` was NULL on **every** `leader_trades` row
of **every** venue, because the column was never written at all (see #8).
An always-empty field was read as evidence about one specific trade.

---

## 8. `leader_trades.route_json` was never written — for any venue, since migration `0018`

**Severity:** Medium — pure observability, no effect on any trading
decision. But it directly caused the misdiagnosis in #7, so its cost was
not zero.

**Status: FIXED (2026-07-27).** `NewLeaderTrade` gained a `route_json`
field, `Store::record_leader_trade` binds it, and all four recording sites
(actionable buy, non-actionable buy, observed/unresolved buy, and the sell
path) populate it from the resolved `RouteDescriptor`.

**What was happening:** migration `0018` added `leader_trades.route_json
JSONB` alongside the flat `venue` / `resolve_source` / `route_confidence`
columns. The flat three were wired into `NewLeaderTrade` and written from
day one. `route_json` never got a struct field, so the `INSERT` never
referenced the column and it defaulted to NULL on every row.

**Evidence (prod, 2026-07-27):**

| venue | rows | `route_json` non-NULL |
|---|---|---|
| (null) | 187 | 0 |
| v3 | 97 | 0 |
| v4 | 74 | 0 |
| v2 | 23 | 0 |

**Why it mattered more than a missing column usually does:** `route_json`
is the only place a V4 row's `pool_key` is recorded, and the presence of a
`pool_key` is precisely what decides whether a V4 route is evaluable. Its
absence was therefore read as "the PoolKey never resolved" (#7) — a
plausible but unfounded inference, since it was equally absent for the two
tokens whose keys *had* resolved, and for all 97 V3 rows where the concept
does not apply. `venue_registry.route_json` was being written correctly the
whole time, which is what made the discrepancy diagnosable.

---

## 9. Every V4 rejection collapsed into one `gate_reason`, hiding the real V4 funnel

**Severity:** Medium — observability. This is the reason #7 went unnoticed
for the entire window in which V4 detection was broken.

**Status: FIXED (2026-07-27).** `copytrade::watcher::observe_v4` returns a
`V4Observation` that keeps the *blocker* separate from the *telemetry
collected*, replacing a `(Option<f64>, Option<i32>)` return in which
`(None, None)` meant four different things. Distinct reasons now recorded:
`v4_disabled`, `v4_pool_key_unresolved`, `v4_pool_manager_unconfigured`,
`v4_fee_ceiling`, `v4_quote_currency_unsupported`, `v4_sim_error`,
`v4_sim_unsellable`, and `v4_execution_unsupported`.

**What was happening:** the observed-route path computed

```rust
let gate_reason = route.pool_key.as_ref()
    .and_then(|k| fee_ceiling_reason(k.fee, DEFAULT_FEE_CEILING))
    .map(str::to_string)
    .unwrap_or_else(|| format!("{}_execution_unsupported", route.venue));
```

so unless a resolved `PoolKey` exceeded the static fee ceiling, every V4
trade recorded the identical string. In prod that was **65 of 65 V4 buys
(22 tokens, 13.79 WETH of leader flow) in one bucket** — a token whose
`PoolKey` never resolved was indistinguishable from one that resolved
cleanly, simulated successfully, and was blocked only by the missing
executor.

`v4_execution_unsupported` now means what its name always implied: every
static check passed and the sim proved a round trip, so the only thing
between that trade and a copy is Work Package C1-C4. Counting that bucket
alone measures the real V4 opportunity.

**Related, deliberately left as-is:** `pool_key::classify_hook` is now
called and its verdict logged, where before it was exported, unit-tested
and referenced by nothing on any production path. It is recorded, not
gated on — a hook that can rewrite swap amounts is exactly the case the
round-trip sim exists to prove or disprove, so letting it pre-empt the sim
would reject pools the sim would clear. Turning hook risk into an
executability gate belongs with C1, where V4 first becomes executable.

**Measured scope caveat, worth keeping in view:** of the 18 pools whose
keys this fix recovers, only 4 are native-ETH-quoted (which
`venues::sim` requires outright) and only 2 of those are also hook-free
with a fee inside the ceiling. Eleven use hook
`0x4e3468951d49f2eea976ed0d6e75ffcb44a9a544` and are non-native-quoted,
putting them behind two scope decisions already taken deliberately
(WETH-quoted V4 out of scope per the parent plan's C3; that hook family
multi-hop-only per its §10). So this fix restores *visibility* into 13.79
WETH of V4 flow; it does not make most of that flow copyable. Sizing C1
off the headline number would overstate the return.

---

## 10. V4 route extraction took the *first* pool in the receipt, never checking it traded the copied token

**Severity:** Medium today, **Critical the moment C1-C4 lands.** Paper-only
right now: V4 has no live entry path (migration `0029`'s `CHECK` rejects
`mode='live' AND route_venue='v4'`), so the damage was confined to fabricated
paper telemetry. Run the same code path with a live V4 executor and it spends
real capital buying a token nobody asked for, then tries to exit a position it
never held. This is the best possible time to fix it and the worst possible
thing to carry into C1.

**Status: FIXED (2026-07-27).** Found while investigating why V4 paper position
#789 reported "0 tokens".

**What was happening.** `extract::has_v4_swap_evidence` returned the first
`PoolManager.Swap` log in the receipt:

```rust
for log in receipt.inner.logs() {
    if log.topics().first() == Some(&topic0) {
        let pool_id = log.topics().get(1).copied()?;
        return Some((pool_id, log.inner.address));   // <- first match wins
    }
}
```

Nothing downstream ever asked whether that pool trades the token being copied,
and nothing could: a `PoolManager.Swap` log carries only a `PoolId`, and
mapping a `PoolId` to its currencies needs the `PoolKey`, which lives outside
the receipt. So the check was not merely forgotten, it was impossible at the
layer that was making the decision.

The leader tx behind #789
(`0xabc2372560dbcf626338c3d2b273ede7d21443572f3cfc75807cfa8a0237f295`) has
**five** `PoolManager.Swap` logs across **three** pools — a three-hop route,
native ETH → `0x5fc5…` → `0xe93237…` → `0x3970…`:

| Swap | Pool | Currencies | Trades the copied token |
|---|---|---|---|
| logIndex 60 | `0x54f788…` | native ETH / `0x5fc5…` | no ← **selected** |
| logIndex 64 | `0x9194a5…` | `0x5fc5…` / `0xe93237…` | no |
| logIndex 69, 71, 78 | `0xa1bd7f…` | `0x3970…` / `0xe93237…` | **yes** |

So hop 1's pool was attached to a token that only appears in hop 3. The paper
sim then priced that unrelated pool, and `0.0156` WETH bought `3.05e-11` of the
*wrong* asset at an implied `511,616,666` WETH/token.

**Three independent failures had to line up, and all three are fixed:**

1. **The extractor couldn't see the question.** Now
   `extract::v4_swap_candidates` returns *every* distinct pool and
   `copytrade::resolve::select_v4_route` — which has registry and RPC access —
   resolves keys and picks the pool whose `PoolKey::contains` the token.
2. **The sim couldn't detect the mismatch.** `simulate_paper_buy_v4` took a
   `PoolKey` and no token, so it had no way to know it was pricing the wrong
   asset. It now takes the expected `token` and refuses outright
   (`ensure_key_trades_token`), as does `simulate_paper_sell_v4`, `v4_paper::try_open`,
   and `v4_paper::manage` (which also covers the crash-recovery path).
3. **The dust passed every quality check.** `ok` required only `tokens > 0.0`,
   and the round trip through the wrong pool was internally consistent — a
   perfectly ordinary 249 bps haircut. `buy_fill_is_actionable` now enforces
   `MIN_FILL_TOKENS` (1e-6), shared by the V3 and V4 buy sims.

**Two consequences beyond the wrong-pool position:**

- **V4 was masking executable V3 routes.** The old code returned a V4 route for
  *any* receipt containing *any* `PoolManager.Swap`, before looking at the token
  at all. A leader tx that swapped one token on V4 and another on V3 filed the
  V3 one — genuinely copyable — as observed-only. V4 selection now declines and
  falls through to the V2/V3 extractor.
- **Multi-hop had no representation.** Every multi-hop V4 route was silently
  flattened onto one arbitrary pool. `RouteDescriptor::v4_pool_count` now
  records the hop count and `observe_v4` reports `v4_multi_hop`, which is the
  honest reason (§10 of the parent plan puts multi-hop out of scope) rather
  than the misleading `v4_pool_key_unresolved`, which would imply the route is
  one indexer warm-up away from being copyable.

**Also fixed: the two gates could disagree.** `observe_v4` establishing a
blocker and `v4_paper::try_open` opening a position were independent, so #789
exists with a recorded `gate_reason` that was itself a rejection. `try_open` is
now gated on the observation finding no blocker but the missing executor.

**Cost discipline.** Naively resolving a key per candidate would put up to three
genesis scans (~1.7s, 60 CU each) on the hot path. All candidates are checked
against the `v4_pools` registry first (one indexed read each, no RPC); the
`Initialize` fallback is reserved for single-hop receipts, where the pool can
still become executable. For multi-hop, the hop count alone already rules the
route out, so pinning down which hop holds the token buys nothing.

**Poisoned rows self-heal.** The resolver's warm tiers return before receipt
extraction, so a bad `venue_registry` row would otherwise replay forever.
`resolve_v4_pool_key` now distinguishes "no key yet" (retry) from "this pool
provably doesn't trade this token" (`V4KeyResolution::WrongPool` → drop the
cache entry and the row, then fall through to Tier 2 and re-derive from the
receipt already in hand, on the same trade).

**Prod cleanup performed:** 3 `venue_registry` rows named a pool that doesn't
trade their own token — and two *different* tokens both pointed at pool
`0x54f788…`, the shared first hop, which is the fingerprint of "take the first
swap". Deleted so they re-resolve. Position #789 closed as `invalid_route`.

**Display, which is why it looked boring:** the Telegram alert rendered
`3.05e-11` as `0 tokens`, because `toLocaleString()` rounds to whole numbers by
default. A wrong-token position looked like an uninteresting empty fill.
`formatTokens` now keeps significant digits for sub-1 amounts.

---

## Summary / Priority Order

| # | Issue | Impact | Status |
|---|---|---|---|
| 1 | `rug_liquidity` false-positives (balance-delta heuristic) | High — exits winners early | **FIXED** — dual-balance (WETH + token) co-drop discriminator |
| 2 | Rugged position retries exit forever (fixed slippage floor, dead ladder config) | Critical — stuck position, alert spam | **FIXED** — `exit_slippage_ladder_bps` wired into `execute_sell` (+10000 dump rung), bounded give-up, single alert |
| 3 | Recon 1% tolerance too tight for taxed tokens | High (latent) — can fabricate a 100% loss on a healthy position at restart | **FIXED** — configurable `recon_tolerance_bps` (5% default) + second-read confirmation; #294 confirmed as an instance of exactly this and recovered for +0.0049 WETH |
| 4 | Safety verdict stale by the time a delayed/confirm-mode entry fires | Medium — buys into tokens that became unsellable after the gate decided | **FIXED** — `fresh_entry_check` re-runs liquidity + honeypot sim immediately before `live_enter`'s buy |
| 5 | Selective allowance-bypass claw-back template drains swapper post-buy | Critical — real capital seized by a third party seconds/minutes after a clean buy | **FIXED** — metadata-stripped bytecode fingerprint blocks the known template pre-sim; unknown variants get logged on `recon_missing_balance` for future blocklisting |
| 6 | Sell proceeds recorded from pre-send mark estimate, not actual WETH received | Critical — fabricated ~0.095 WETH of phantom PnL, hid real rug losses | **FIXED** — `execute_sell`/`execute_buy` record on-chain Transfer amounts, floored at the contract's `min_out`; `deploy/backfill-sell-proceeds.py` corrects history |
| 7 | V4 `PoolKey` fallback searched exactly one block (`eth_getLogs` defaults `fromBlock`/`toBlock` to `latest`) | Medium, not a live blocker (V4 has no live path) — 0 of 18 leader-traded pools ever resolved; 20 of 22 V4 tokens permanently stuck on a key-less route | **FIXED** — explicit `earliest`→`latest` range behind a unit-tested `initialize_filter`; `ensure_v4_pool_key` re-resolves on Tier 0/1b with a bounded retry budget; `deploy/backfill-v4-pool-keys.py` warms existing pools |
| 8 | `leader_trades.route_json` never written for any venue since migration `0018` | Medium — observability only, but caused #7's misdiagnosis (an always-NULL field read as evidence about one trade) | **FIXED** — `NewLeaderTrade.route_json` added and populated at all four recording sites |
| 9 | All V4 rejections collapsed into a single `v4_execution_unsupported` `gate_reason` | Medium — hid #7 for its entire duration; 65 of 65 V4 buys (13.79 WETH) in one indistinguishable bucket | **FIXED** — `observe_v4`/`V4Observation` separate blocker from telemetry; eight distinct reasons, and `v4_execution_unsupported` now means "only the executor is missing" |
| 10 | V4 extraction took the first `PoolManager.Swap` in the receipt without checking it trades the copied token | Medium now (paper-only), **Critical once C1-C4 lands** — would buy the wrong token with real capital. Opened #789 on an unrelated pool; also masked executable V3 routes sharing a tx with a V4 swap | **FIXED** — `v4_swap_candidates` + `select_v4_route` pick the pool that `contains` the token; sims take the expected token and refuse a mismatch; `MIN_FILL_TOKENS` floor; `v4_multi_hop` reason; poisoned rows self-heal via `V4KeyResolution::WrongPool` |

**~~Immediate operational note:~~ RESOLVED (verified 2026-07-26).** This entry
previously flagged that `/radar/prod/MAX_SLIPPAGE_BPS` was still `9900` (99%)
in SSM from the #294 incident and needed reverting to `2500` before the next
live entry. Read directly from SSM on 2026-07-26: it is **`2500`**. No action
outstanding. (Kept rather than deleted so the paper trail from #294 stays
intact — but this is no longer a go-live blocker.)
