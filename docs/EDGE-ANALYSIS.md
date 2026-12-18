# Edge Analysis — "do we actually have an edge?" investigation

_Started 2026-07-14, immediately after the Phantom PnL fix (`docs/BUGS.md` #6) landed
and the corrected books made the operator doubt the bot's edge for the first time. This
doc exists so that investigation can be picked up in a fresh chat without re-deriving
everything. It is a running research log, not a design spec — update it as the
investigation continues rather than starting a new doc, unless it graduates into an
actual implementation plan._

## How to resume this in a new chat

Paste this doc (or link it) and say what you want to do next. The live options on the
table at the time of writing are, in priority order:

1. **Paper-pilot the entry-MC floor gate, then follow §13's staged plan (§13)** — the
   strongest, cleanest finding in this doc so far: `<5k` MC entries net −0.566 WETH across
   144 trades (20.8% win rate) vs +0.92 WETH net for everything else combined (`>=20k`
   alone: 55.4% win rate), p≈9×10⁻¹² on the win-rate gap, and cutting `<5k` only forfeits
   9.2% of total winner-WETH. **Implemented in code this session** (migration `0013`,
   `Config.entry_min_mc_weth`, `execution::entry`'s new tail-guard, live MC recording on
   `positions`/`pending_entries` so future validation won't need §13's after-the-fact
   backfill again) but shipped **disabled by default** — set `ENTRY_MIN_MC_WETH=2.7` to
   pilot it in paper mode. Do NOT widen the cutoff toward `20k` without re-running the
   trade-off math on fresh data first — see §13's "staged plan" subsection. A separate,
   heavier follow-up (§13's "full-population check") would pull MC for the full
   8,087-token labeled universe to check whether the `score<55` gate is independently
   dropping any high-MC winners — scoped but not run.
2. **Cross-validate or act on the GMGN smart-money finding (§11)** — thin but real: passes
   the win-vs-rug separation and the net-WETH trade-off test for the first time since the
   deployer blocklist, but on a single 333-trade window, not an independent large-sample
   validation. Either cross-validate against a second window before trusting it, or pilot
   it paper-mode-only as a `smart_degen`-early-buyer entry veto.
3. **Dig into the 45 one-shot rugs further** — buyer/funder-wallet forensics is a closed
   dead end (§7a); bytecode similarity clustering on the 12 `rug_sim` cases is the one
   remaining untried candidate.
4. **Re-litigate the frenzy guard** — currently shipped in code but disabled by default
   (`ENTRY_MAX_BUYERS_PER_MIN=0.0`). Do not re-enable without a methodology that isn't
   conditioned on our own entry gate's sample selection (see §5 for why the first attempt
   was wrong).
5. Something else the operator has thought of since.

~~Do the stop_loss entry-quality deep-dive~~ — **done, closed negative, see §10.**
`top10_pct`/`haircut_bps` (the two features §6 flagged as cleaner than raw score) turn
out to be saturated the same way score is, once restricted to our own gate-passed
population. No entry-time filter on either feature (alone or combined) beats the
"keep ≥95% of trailing winners" bar without giving back more profit than it saves. Don't
re-attempt this with the same features — it needs genuinely new data (see §10's closing
note), not a new cut of what we already have.

~~Build the self-growing deployer blocklist~~ — **implemented, uncommitted, see §7's
"Implemented" subsection and "Code state" below.** Deployer now captured at detection
time (`main::run_ingestion`, on-chain tx-sender resolution), blocklist computed live off
`positions.close_reason` (self-growing, no snapshot table), hard-rejected at the top of
`pipeline::run` before any RPC/sim spend. Builds/lints/tests clean locally; **not yet
committed or deployed** — production is still at `f0a8bcc`.

Key facts to orient with immediately:

- **Current DB state**: 12,147 total launches detected, 2,948 passed the safety gate,
  8,087 have a labeled outcome (`died`/`rugged`/`survived`/`ran`), 221 of those were
  actually traded live by us. **The outcomes tracker is now disabled** (RPC + resim cost
  too high to run continuously) — the 8,087 is a fixed historical snapshot, not a
  growing dataset. Only 20 of our own 221 live trades carry an outcome label at all; any
  future analysis that needs outcome labels for *our own* trades will mostly come up
  empty, and any label-dependent feature (e.g. a per-deployer rug-rate computed from
  outcome labels) will not keep improving on new tokens going forward. Prefer
  `positions.close_reason` (which we generate ourselves, for free, on every trade we
  actually take) over the outcomes tracker for anything that needs to keep working.
- **The bot's exit logic is NOT the problem.** Anything that ever moved ≥1.5x from entry
  was net profitable (+0.147 WETH combined); anything that never moved lost money
  (−0.125 WETH combined). The exit engine correctly triages what it's given.
- **The bot's entry selection IS the problem**, but not uniformly — score (and, per §10,
  `top10_pct`/`haircut_bps` too) has real predictive power at full-population scale, it's
  just saturated within the narrow `score >= 55` band we actually trade in. §10 closed
  out the search for a fix using currently-computed features — that door is now closed;
  the deployer blocklist (§7) is the only validated lever left.
- **Code changes from this session are uncommitted** (see "Code state" below) and
  **nothing new from this session has been deployed** — production core is still at
  commit `f0a8bcc` (the Phantom PnL fix). Do not assume the frenzy-guard code or its
  disabling is live; it only exists locally until committed + deployed.

---

## 1. Why this started

After fixing the Phantom PnL bug (execute_sell was recording pre-send expected WETH
instead of actual on-chain-received WETH — see `docs/BUGS.md` #6) and backfilling
historical data, the corrected numbers looked much worse than the dashboard had been
showing:

| metric | phantom (pre-fix) | corrected (post-fix) |
|---|---|---|
| win rate | 55% | **42.5%** |
| median trade | +0.00025 WETH | **−0.00053 WETH** |
| avg trade (221 live, closed) | +0.0005 WETH | **+0.00008 WETH** (noise-level) |
| total | +0.098 WETH | +0.0185 WETH |

The operator's reaction: _"i don't think we have an edge anymore."_ Everything below is
the investigation that followed.

## 2. Where the corrected PnL actually comes from

By `close_reason`, corrected:

```
trailing (88):        +0.189   <- the only real profit engine
kill/misc (2):         +0.005
------------------------------
stop_loss (68):        -0.083   <- BIGGEST loss source (46.5% of all losses)
rug_liquidity (20):     -0.043
rug_sim (14):           -0.020
recon_missing_balance (8): -0.014
exit_unsellable (6):    -0.008
time_decay (8):         -0.007
------------------------------
NET:                    +0.018 WETH (~221 closed live trades)
```

Total losses −0.178 WETH across 127 losing trades; total gains +0.201 WETH across 94
winners. Gas is negligible (0.0036 WETH total, ~2% of gross losses) — not a factor
anywhere in this analysis.

**Key finding: `stop_loss` alone (46.5%) is almost as big as every rug/honeypot category
combined (47.3%).** This was surprising — the instinct is to blame rugs, but stop-loss
bleeding is the bigger bucket, and it's death by a thousand cuts (68 trades, tightly
clustered losses, worst single one only −0.0024 WETH), not a few blowups.

## 3. Is it the trades themselves, or how we manage them?

Checked whether stop-loss/rug trades ever showed real upward momentum before failing, by
comparing `peak_price_weth / entry_price_weth` for each closed position:

- **34 of 68 stop_loss trades (50%) never moved at all** (peak stayed under 1.1x entry)
  — dead on arrival, no real trade to manage.
- Only 13 of 68 (19%) pumped ≥1.5x and then reversed — a genuine timing/exit loss.
- Winners (trailing) ran to a median 2.66x, avg 3.27x before trailing kicked in.

Bucketing **every** closed trade by how far price ever ran above entry, regardless of
close reason:

| how far it ran | n | net WETH |
|---|---|---|
| flat, never moved (<1.05x) | 37 | **−0.051** |
| small move (1.05–1.5x) | 50 | **−0.074** |
| real move (1.5–3x) | 97 | +0.042 |
| big run (3x+) | 37 | +0.105 |

**Conclusion: the exit engine is correct and not broken.** Anything that moves is
profitable; anything that doesn't lose money, cleanly, exactly like a working
trailing-stop/stop-loss system should. The losses are concentrated almost entirely in
entries that were never going to work — **this is a selection problem, upstream of the
exit engine, not an exit/timing problem.**

## 4. Why our own 221-trade sample said the score was "flat" (and why that was misleading)

Joining every closed **live trade** to its entry-time score:

| bucket | n | net WETH | score | buyers | funding | top10% | buy/sell | bpm |
|---|---|---|---|---|---|---|---|---|
| win (trailing) | 88 | +0.189 | 62.1 | 36 | 7.0 | 67 | 8.8 | 60 |
| stop_loss | 68 | −0.083 | 62.3 | 47 | 12.5 | 60 | 6.2 | 67 |
| rug | 35 | −0.062 | 61.5 | 30 | 69 | 69 | 16.8 | 53 |
| unsellable | 14 | −0.022 | 66.4 | 83 | 0.5 | 41 | 7.9 | 140 |

Score is ~62 across every single bucket. This made it look like the score has **zero**
power to separate winners from losers. That conclusion turned out to be an artifact of
**selection bias**: our entry gate already filters to `score >= 55`, so our own trade
sample only ever sees the top slice of the full score distribution — like asking "does
height predict basketball skill" only among people already 6'5"+. See §6 below for the
full-population re-analysis that resolved this.

## 5. The frenzy guard — built, then overturned (IMPORTANT — read before touching this code)

From the table above, the `unsellable` bucket averaged **140 buyers/min** at entry vs.
**~60** for `trailing` winners. This looked like a clean "bundled bot swarm" tell, so a
tail-risk veto was built: reject entries where buyer velocity at the entry checkpoint
exceeds a cap (mirrors the existing age/multiple staleness guards in
`core/src/execution/entry.rs`).

**Shipped (uncommitted) as:**
- `Config::entry_max_buyers_per_min` (`core/src/config.rs`)
- `EntryParams::max_buyers_per_min` + the veto itself in `decide_entry`
  (`core/src/execution/entry.rs`)
- Wired through `pipeline.rs` (`EntryInputs.buyers_per_min = s.buyers_per_min`)
- Unit tests: `skips_when_buyer_velocity_is_a_frenzy`,
  `enters_at_exactly_the_frenzy_cap`, `frenzy_cap_of_zero_disables_the_guard`
- Env var: `ENTRY_MAX_BUYERS_PER_MIN` (`core/.env.example`)

**Then overturned the same session.** A full-population forensic pass (§6, 8,087
labeled outcomes — not just our 221 trades) checked whether a 120bpm cap would actually
have hit real winners at scale:

| label | n | % over 120bpm |
|---|---|---|
| **ran** | 69 | **36.2%** |
| survived | 259 | 10.4% |
| died | 540 | 4.4% |
| rugged | 1,009 | 3.5% |

**Reversal.** At full-population scale, high early buyer velocity is a feature of real
winners, not a honeypot signature — only 3.5–4.4% of rugged/died tokens exceed the cap,
but 36% of eventual winners do. The guard, if enabled, would have rejected over a third
of our best future trades while barely touching bad actors. The original n=221 finding
was real but the conclusion drawn from it was wrong, because that sample was already
conditioned on passing our own `score >= 55` filter (the same selection-bias trap as
§4) — classic Simpson's-paradox-shaped small-sample trap.

**Current state: the mechanism is still wired in code but disabled by default**
(`entry_max_buyers_per_min` defaults to `0.0`, was `120.0`). Do not re-enable without a
methodology that avoids this selection bias (e.g. testing on the full outcomes universe,
not a sample already filtered by our own gate).

## 6. Full-population analysis (8,087 labeled outcomes) — score DOES have real power

The outcomes tracker labels every token that passed the safety gate, not just the 221 we
traded — 2,948 passed-gate tokens, 8,087 rows with outcome labels total (`died`: 4,291,
`rugged`: 3,294, `survived`: 347, `ran`: 69). This is ~13x our own trading sample and has
far less survivorship bias.

**Anomaly check first, and dismissed:** `rugged` tokens showed avg +4.56 `return_1h`,
which looked backwards. Resolved: only 279 of 3,294 rugged tokens (8.5%) ever got a
`return_1h` reading at all (most died/got pulled before 1h), and 100 of those 279 show
>5x returns — a thin/illiquid-pool price-spike artifact right before the final drain,
not real value. Not a real signal, discard.

**Main finding**, joining each token's *earliest* score checkpoint to its eventual
outcome label:

| label | n | score | buyers | funding | top10% | bpm | haircut_bps |
|---|---|---|---|---|---|---|---|---|
| ran | 69 | **55.7** | 43.9 | 1.80 | **68.9** | 87.5 | **33** |
| survived | 259 | 47.9 | 23.2 | 4.06 | 85.0 | 46.3 | 93 |
| rugged | 1,009 | 44.7 | 14.2 | 1.12 | 91.4 | 28.5 | 141 |
| died | 540 | 37.3 | 13.8 | 3.64 | 87.4 | 27.7 | 195 |

At full scale, score cleanly ranks `ran > survived > rugged > died`. It IS predictive —
our own sample just sits entirely in the saturated top slice where it stops
discriminating.

Two features are cleaner discriminators than score itself, and **both are already
computed at gate time but underused in the score formula**:

- **`top10_pct` (concentration)**: `ran` tokens are dramatically less concentrated
  (68.9%) than `died`/`rugged` (87–91%). Currently worth only 7 of 100 score points
  (`core/src/scoring.rs`).
- **`haircut_bps` (the honeypot sim's exit-friction estimate)**: `ran` tokens show
  **33bps** vs died/rugged at **141–195bps** — a 4–6x gap. Currently only used as a
  binary gate cutoff (`max_haircut_bps=350`), never as a graded score input.

**Not-yet-explored implication**: reweighting the score formula to lean harder on
concentration and haircut (and less on raw buyer-count/velocity, which §5 showed is
unreliable) is a promising, not-yet-attempted lever. Nobody has built or tested this
yet — flagged here as a candidate, not a recommendation.

## 7. Deployer forensics — real but narrow signal, validated out-of-sample

### Why: the `launches.deployer` column exists but was never populated

```35:40:core/src/detector.rs
        pool_address: pool.to_lowercase(),
        weth_is_token0,
        fee_tier: fee,
        deployer: None,
        launch_block: block,
    })
```

Deployer reputation (has this wallet rugged before?) is a standard rug-detection
feature we were structurally blind to.

### Methodology

Robinhood Chain (Arbitrum Orbit L2, chain id 4663) has **no public mempool** — it uses a
centralized first-come-first-served sequencer (confirmed via chain docs), so mempool
monitoring is not a viable defense on this chain (nothing to watch, no gas-based
reordering to exploit either way). Deployer identity, resolved after the fact, is the
practical alternative.

Used **Blockscout's public v2 API** (`https://robinhoodchain.blockscout.com`), free, no
API key needed for basic reads:

```
GET /api/v2/addresses/{token_address}
```

returns `creator_address_hash` and `creation_transaction_hash` directly — much cheaper
than tracing raw RPC to find the contract-creation tx.

Sampled 439 tokens from the full outcome-labeled universe: all 69 `ran` + 250 random
`rugged` + 120 random `died`. Fetched each one's deployer via 12-way parallel `curl` +
`python3 -c 'json...'` extraction (see the fetch script pattern below if resuming this
work), loaded into a scratch table `research_deployers` (token_address, label,
deployer — lowercased for matching).

### Discovery-sample finding

| deployer | n_tokens (in sample) | ran | rugged | died |
|---|---|---|---|---|
| `0x2ecfb98bce4f3616115e4a2a7a2379af388dfbaa` | 104 | 0 | **104** | 0 |
| `0xf193ede778a92dc37cb450a1ef1565ed1e8b7964` | 44 | 0 | **44** | 0 |
| `0xc70e510e14710ea535cab7b2414860af63feab79` | 40 | 0 | **40** | 0 |
| `0x52453b4289a6c3a70bb8b4682bcd3d8731267e28` | 25 | 2 | 0 | 23 |
| `0x6e4910ea5a04376032f6564da9a9e4e88b7a87c1` | 10 | 2 | 0 | 8 |
| (4 smaller groups) | ≤7 each | mixed, mostly `died` | | |

Three addresses account for 188 of 250 sampled `rugged` tokens (75%) and **zero** `ran`
tokens. Diversity check: `ran` tokens have a 0.971 unique-deployer ratio (almost every
winner has a fresh, never-repeated deployer — genuine organic launches); `rugged` tokens
have only 0.219 (heavily concentrated in a small number of repeat serial operators).

### Out-of-sample validation against our own 221 live trades

This is the important check — a genuinely separate sample from the one that discovered
these addresses. Fetched deployers for all 221 of our own traded tokens and checked
overlap:

| group | n (of 221) | net WETH | rugs | wins |
|---|---|---|---|---|
| **confirmed serial rugger** (`0xf193ede7...`) | 5 | **−0.009** | **5** | **0** |
| prolific "content mill" (`0x6e4910ea...`) | 55 | +0.020 | 0 | 20 |
| everyone else | 161 | +0.011 | 45 | 68 |

**Validated, real signal**: every one of the 5 times we traded a token from the
confirmed-bad deployer, it rugged us. Zero false positives, zero wins lost. Blocking
this one address would have cleanly avoided −0.009 WETH at zero cost.

**Honest limitation**: those 5 trades are only 10% of our 50 rug losses. The other 45
rugs each came from a distinct, never-repeated deployer address — one-shot wallets, as
expected from operators deliberately avoiding a reputation trail. **Address-based
blocking alone only ever catches the "lazy repeat offender" minority (~10% of rug
losses), not the majority.**

**Unexpected, non-actionable side finding**: `0x6e4910ea...` (the "content mill") alone
accounts for 55 of our 221 trades (25% of everything we've ever traded) and is net
+0.020 WETH — a legitimately prolific, non-malicious token factory. Interesting context;
NOT recommended as a "whitelist this deployer" feature without much more validation —
positive-inference from one address is much shakier than negative-inference from a
proven rugger.

### Implemented (2026-07-14, uncommitted — see "Code state")

Built the **self-growing deployer blocklist**, not a one-time snapshot:

1. **Deployer capture at detection time**: `main::run_ingestion` now resolves the
   `PoolCreated` tx's sender (`chain::resolve_tx_sender`, a `get_transaction_by_hash` →
   `.from` read — the same on-chain pattern already used for swap originators in
   `funding.rs`, not the Blockscout API the research used) and sets `launch.deployer`
   before the launch is ever persisted, bounded by a 5s timeout so a slow RPC can't
   stall the ingestion loop. `decode_pool_created` itself is untouched (still
   `deployer: None` — the resolution happens one layer up, where the tx hash is
   available). This uses the pool-creation tx's sender, not the token contract's
   `CREATE` tx — a reasonable proxy since on this chain's launchpad-style tokens the
   same wallet typically deploys the token and creates the pool together, but not
   identical to Blockscout's `creator_address_hash` if those ever diverge.
2. **Self-growing, not a snapshot table**: `Store::is_deployer_blocklisted` computes the
   answer live from `positions` JOIN `launches` on every call (any position closed
   `rug_liquidity`/`rug_sim`/`recon_missing_balance`/`exit_unsellable` blocklists that
   launch's deployer) — no separate mutable list to maintain or backfill, always in sync
   with the latest close. Deliberately keyed on `positions.close_reason` (ours, free,
   keeps growing), not the outcomes tracker's labels (disabled going forward — see the
   note at the end of §10).
3. **Hard-reject at the top of `pipeline::run`**, before any RPC/sim spend — the
   cheapest possible reject, ahead of even the bytecode/liquidity checks inside
   `run_gate`. A missing/unresolved deployer just skips the check (fails open), as does
   a DB error on the lookup itself (logged, not fatal — an infra hiccup isn't a finding
   about the token).

New migration `0012_deployer_blocklist_indexes.sql` (index on `launches.deployer` and
`positions.close_reason`, since the lookup is now on the hot path). New tests:
`tests/store.rs`'s `deployer_is_blocklisted_after_a_confirmed_rug_close`,
`stop_loss_and_trailing_closes_do_not_blocklist_a_deployer` (the entry-quality outcomes
§10 found must NOT count as deployer misconduct), and
`deployer_blocklist_is_scoped_to_the_specific_deployer` — all pass against the local DB.
`cargo build`/`cargo clippy --all-targets`/`cargo test --lib` (111 tests) all clean; no
new warnings.

Why this compounds even though it only explains 10% of *historical* rug losses: the
confirmed rugger (`0xf193ede7...`) still has ~39 more tokens in the wider universe we
haven't traded yet. A live blocklist starting today blocks those *before* we ever risk
capital on them — the historical 5-trade sample only shows what happened before we
recognized the pattern, not what a running blocklist prevents going forward. **Not yet
live**: uncommitted/undeployed, same as the frenzy-guard code — see "Code state" below.

**Not solved by this**: the 45 one-shot rugs (90% of rug losses). See §7a below — the
buyer/funder-side angle was tried and ruled out. Bytecode similarity clustering remains
the one untried candidate.

## 7a. Buyer/funder-side forensics on the 45 one-shot rugs — investigated, ruled out

Tried the "cross-token wallet overlap" idea from §7's candidate list: even though each
of the 45 one-shot rugs used a distinct, never-repeated *deployer*, do the same *early
buyer* wallets (or their upstream funders) show up across many of them? If a rug crew
rotates disposable deployer wallets but reuses buyer/funding infrastructure, that would
be a second, independent, self-growing blocklist signal.

**Methodology**: pulled the first ≤8 unique buy-tx senders (`eth_getTransactionByHash`
`.from`, the true tx originator, not the Swap log's `recipient` which is often a router
— see `core/src/chain/swaps.rs`'s doc comment on `SwapEvent.trader`) for each of the 45
tokens via `eth_getLogs` on the pool + `eth_getTransactionByHash`, using the public RPC
(`https://rpc.mainnet.chain.robinhood.com`, no key needed for reads). Cross-referenced
against `wallet_funding_edges` (the existing M2 funding-resolver cache) for shared
upstream funders even when buyer wallets differed.

**Looked dramatic at first**: one wallet appeared as an early buyer in 16 of the 45
one-shot rugs; several funding addresses fed 2-17 distinct disposable buyer wallets
across 9-13 different rug tokens — classic sybil-funding-hub shape.

**Then cross-checked against 40 sampled winning (`trailing`) trades before believing it**
(the same discipline that caught the frenzy-guard mistake in §5) — and it fell apart:
every single one of the "repeat" buyer wallets and funding hubs ALSO shows up feeding
winning tokens, at comparable or higher rates. The top rug-repeat-buyer (16 rug tokens)
appeared in 9 of 40 sampled wins — proportionally *more* active on winners than rugs.

**Conclusion: this chain's early-buy activity is dominated by generic, indiscriminate
sniper bots** that probe essentially every new pool within the first few blocks
(consistent with ~4 launches/min and near-zero gas cost — nothing stops a bot from
buying everything). They can't distinguish a rug from a runner any better than our score
can. This ties together several earlier findings: buyer count, buyers/min (§5), and now
buyer/funder *identity* are all dominated by this same undifferentiated bot noise.
**Deployer identity (§7) remains the only signal in this entire investigation that
validated cleanly out-of-sample** — because the deployer is the one actor who actually
knows, at creation time, whether they're about to rug. Buy-side forensics, in any form
tried so far, do not help.

This also retroactively explains *why* buyer-side signals keep failing: the market's
buy-side is not signal, it's noise from bots with no information advantage. Don't
re-attempt buyer/funder-wallet-based filtering without a fundamentally different
approach (e.g. filtering by *behavior pattern* — timing precision, gas bidding, wash-sell
loops — rather than by wallet *identity*, since identity clearly isn't a stable
attacker/legitimate-user separator here).

**Remaining untried candidate for the one-shot bucket**: bytecode similarity clustering
beyond the existing exact-hash fingerprint check
(`core/src/safety/bytecode.rs`'s `KNOWN_CLAWBACK_FINGERPRINTS`), to catch *variants* of
known rug templates. Worth noting before investing in this: of the 45 one-shot rugs,
only 12 were `rug_sim` (contract-level honeypot flip, where bytecode differences would
plausibly matter) — the other 33 were `rug_liquidity`/`recon_missing_balance`/
`exit_unsellable`, which are behavioral (deployer pulls LP, or a tax/transfer quirk),
not necessarily anything visible in the bytecode itself. Bytecode clustering's ceiling on
this specific bucket may be lower than it first appears; scope it to the `rug_sim`
subset specifically if pursued.

## 8. Smart-wallet signal — shelved, not pursued further

Earlier in this investigation, `scoring::TokenMetrics::smart_wallets_in_first_10`
(worth 25 of 100 score points) was found to be permanently zero — never incremented
anywhere in `core/src/metrics.rs` — and `liquidity_growing` (5 points) fires essentially
never (1 out of 11,148 scored checkpoints), because the accumulator doesn't even track
buyer *order*, only a `HashSet`.

The operator flagged low confidence in this direction ("i'm not too confident in this
smart wallet signal" / "i never said to drop smart wallet. i'm just not confident
anymore") — not rejected outright, just not prioritized. It remains a real gap (25% of
the score formula is structurally dead code) but implementing it requires new data
capture (ordered early-buyer tracking) and a labeling scheme (what makes a wallet
"smart"?) that doesn't exist yet — much higher-effort than the deployer work, and
currently de-prioritized relative to it.

## 9. Mempool monitoring — investigated, not viable on this chain

Robinhood Chain is an Arbitrum Nitro L2 with a **centralized, first-come-first-served
sequencer** (confirmed via `docs.robinhood.com/chain` and Blockscout's Mempool dashboard,
which the operator screenshotted showing "No transactions found" when filtered to
Robinhood Chain). There is no public mempool to watch, and no gas-based transaction
reordering exists on this chain either way — fees don't jump a transaction ahead of
others already queued. This rules out front-running defense as a category entirely, but
also means the bot itself can't be sandwiched.

What IS realistic (not yet built, lower priority than the deployer blocklist):
- Our rugs close at median 76–97s after open, with 10% inside ~10 seconds. A single-tx
  full drain can't be reacted to in time regardless of detection speed — those need to be
  prevented at entry (deployer reputation, score reweighting), not caught mid-flight.
- Where reaction speed *could* help: staged/tranche dumps. We already hold a live
  per-pool swap WebSocket subscription during the scoring window
  (`chain::swaps::stream_pool_swaps`); extending that into the position-manager hold
  period (currently a 3s poll, `RUG_CHECK_INTERVAL` in `core/src/execution/manager.rs`)
  would cut detection latency to ~100-300ms for staged rugs specifically.
- Watching a held position's deployer address for outbound token transfers during the
  hold (an early-warning precursor signal) — requires deployer capture first (§7).

## 10. Stop-loss entry-quality deep-dive — executed, closed negative (2026-07-14)

Prompted by the operator noticing (correctly) that `stop_loss` (46.5% of all losses) is
bigger than **any individual rug category** — `rug_liquidity` is only 24.2%, `rug_sim`
only 11.2% — even though it only ties rugs when all four rug/honeypot categories are
summed together (47.3%). The deployer/buyer forensics in §7/§7a were the right tool for
rugs (a bad actor to fingerprint) but **do not apply to stop_loss at all**: per §3, 50%
of our 68 stop_loss trades never moved above 1.1x entry — there's no malicious actor
behind a token that just never got real buying interest, so identity-based forensics has
structurally nothing to find there. This is a **selection-quality** problem, not a
forensics problem, and needed a different methodology — ran the full plan below, against
production data via SSM (`<ec2-instance-id>`, `docker compose exec db psql`).

### Step 1 — own-sample entry-time features (68 `stop_loss` vs 88 `trailing`)

Re-pulled `top10_pct`/`haircut_bps` at the latest `scores` checkpoint at-or-before each
position's `opened_at` (i.e. the actual feature values the entry gate saw), split
`stop_loss` by §3's momentum finding (`stop_loss_dead_on_arrival`: peak <1.1x, n=34;
`stop_loss_timing_loss`: peak ≥1.5x, n=13; `stop_loss_other`: n=21) vs `trailing_winner`
(n=88):

| bucket | n | median top10_pct | median haircut_bps | net WETH |
|---|---|---|---|---|
| stop_loss_dead_on_arrival | 34 | 57.8 | 197 | −0.041 |
| stop_loss_timing_loss | 13 | 48.6 | 59 | −0.015 |
| stop_loss_other | 21 | 59.2 | 197 | −0.027 |
| trailing_winner | 88 | 66.4 | 59 | +0.189 |

`top10_pct` is immediately disqualified: **wrong direction** — dead-on-arrival losers
have a *lower* median (57.8) than trailing winners (66.4), the opposite of what §6 found
at full-population scale. `haircut_bps` looks promising at this level of aggregation
(197 vs 59) — but see step 3, this doesn't survive contact with false-positive checking.

### Step 2 — full-population validation (the step that must not be skipped, per §5/§7a)

Confirmed §6's finding holds at full scale: joining every token's earliest `scores`
checkpoint to its `outcomes.label`, `haircut_bps` cleanly separates `ran` (median 1bp,
83% in the "low ≤10bps" bin) from `died`/`rugged` (median ~197bps, >90% in the "high
>70bps" bin). This part of §6 is real and reconfirmed.

### Step 3 — false-positive check against our own winners (the check that killed §5/§7a)

This is where it fails. Binning `haircut_bps` into the observed clusters (`low` ≤10bps,
`med` ~59bps, `high` ~197bps — the sim only ever produces ~9 distinct values, effectively
3 buckets) and cross-tabbing against our own trades:

| bucket | low | med | high |
|---|---|---|---|
| stop_loss_dead_on_arrival (n=34) | 0 | 7 | **27 (79%)** |
| trailing_winner (n=88) | 13 | 40 | **35 (40%), +0.093 WETH** |

The `high` bin catches 79% of dead-on-arrival losses — but it also catches 40% of
trailing winners, **and that bin alone holds +0.093 WETH, roughly half of all trailing
profit.** Rejecting `high`-bin entries would avoid ≈−0.059 WETH of stop_loss losses
(summed across all three stop_loss sub-buckets) while giving up +0.093 WETH of trailing
profit — a **net negative trade**, not an improvement. Threshold sweeps confirm this
isn't a tuning problem: `haircut_bps > 100` rejects 79% of dead-on-arrival trades but
also 40% of trailing winners; `top10_pct > 80` rejects 29% of dead-on-arrival trades but
26% of trailing winners; the OR-combination catches the most dead-on-arrival trades (79%)
at the worst false-positive cost (52% of trailing winners). None come close to the
"keep ≥95% of trailing winners" bar this section set as the success criterion.

### Why: the same saturation effect that hit raw `score` (§4) also hits these features

§6 found `top10_pct`/`haircut_bps` are cleaner discriminators than `score` *at
full-population scale*. That's still true. But both are correlated enough with `score`
and with the existing `max_haircut_bps=350` gate cutoff that our own `score >= 55`,
gate-passed population has already selected away the extreme values where these
features do their discriminating — the exact same trap §4 found for raw score, and §5
found for buyer velocity. There is no cheap threshold hiding in features we already
compute at gate time; all three attempts at this class of fix (frenzy guard, buyer/funder
identity, top10/haircut) have now failed the same false-positive check for the same
underlying reason.

### Conclusion

**Closed negative.** `stop_loss` bleed (46.5% of losses) is not fixable via an entry-time
threshold on any currently-computed feature. The bot's edge is structurally a "trailing
catches the occasional runner" strategy — ~50% of entries are dead weight that costs a
small, consistent stop-loss, and that cost cannot be cut further without genuinely new
data (not a new cut of existing data). Don't re-attempt this with `score`, `top10_pct`,
`haircut_bps`, buyer velocity, or buyer/funder identity — all four are now closed dead
ends for the same reason. The shelved smart-wallet signal (§8) is the one remaining
candidate that would require new data capture rather than a new analysis of old data.

**Side note, not a bug**: the outcomes tracker that provides the `died`/`rugged`/
`survived`/`ran` labels used throughout this investigation is disabled going forward
(RPC + resim cost too high to run continuously) — only 20 of our own 221 live trades
carry a label at all, so it's a fixed historical snapshot, not a growing dataset. Any
future work that wants a "does this keep improving on new tokens" property (e.g. §7's
deployer rug-rate) must be built on `positions.close_reason` (generated for free on every
trade we actually take), not on the outcomes tracker.

## Code state (as of this doc, 2026-07-14 ~21:45 UTC+1)

**Uncommitted, NOT deployed** (`git status --short` at time of writing):

Frenzy guard (§5, disabled by default):
- `core/.env.example` — `ENTRY_MAX_BUYERS_PER_MIN` doc + disabled default documented
- `core/src/config.rs` — `entry_max_buyers_per_min: f64` field, defaults to `0.0`
  (disabled), full history in doc comment
- `core/src/execution/entry.rs` — `EntryInputs.buyers_per_min`,
  `EntryParams.max_buyers_per_min`, the frenzy veto in `decide_entry`, 3 new unit tests
- `core/src/pipeline.rs` — wires `s.buyers_per_min` into `EntryInputs`
- `core/tests/pipeline_gate.rs` — test fixture updated for the new config field

Deployer blocklist (§7, implemented this session):
- `core/src/chain/mod.rs` — `resolve_tx_sender` (generic `get_transaction_by_hash` →
  `.from` primitive)
- `core/src/main.rs` — `run_ingestion` resolves `launch.deployer` from the `PoolCreated`
  tx's sender before persisting (bounded by `DEPLOYER_RESOLVE_TIMEOUT` = 5s)
- `core/src/store/mod.rs` — `Store::is_deployer_blocklisted` (live query, no snapshot
  table)
- `core/src/pipeline.rs` — hard-reject at the top of `run`, before `run_gate`
- `core/migrations/0012_deployer_blocklist_indexes.sql` — supporting indexes
- `core/tests/store.rs` — 3 new integration tests (blocklist trigger, stop_loss/trailing
  exclusion, cross-deployer scoping)

All of the above builds clean (`cargo build`), passes `cargo clippy --all-targets` with
no new warnings, passes all 111 `cargo test --lib` unit tests, and passes all 3 new
`cargo test --test store -- deployer` integration tests against the local DB (also
confirmed migration `0012` applies cleanly). **None of it has been committed or
deployed.** Production core is still running the Phantom PnL fix commit (`f0a8bcc`).

(Unrelated, pre-existing: `tests/store.rs`'s
`poison_pill_tokens_drop_out_of_due_set_after_max_failures` fails locally on `f0a8bcc`
too, before any of this session's changes — confirmed via `git stash` — not a regression
from this work, not investigated further here.)

**Not code — scratch analysis tables on the production DB** (created live during this
session, safe to drop, not part of any migration):
- `research_deployers` (token_address, label, deployer) — the 439-token discovery sample
- `our_deployers` (token_address, outcome, deployer) — our own 221 trades, for the
  out-of-sample validation

These can be dropped (`DROP TABLE research_deployers, our_deployers;`) or kept around for
follow-up queries — they're not referenced by any application code.

## 11. GMGN smart-money wallet tags (Robinhood Chain) — thin positive, not yet trusted (2026-07-15)

Triggered by the operator asking about a copy-trading strategy and pointing at GMGN's API,
which added full Robinhood Chain support 2026-07-13 (`token`/`market`/`portfolio`/`track`
minus `kol`/`smartmoney`/`signal`/`cooking`). GMGN maintains its own wallet-quality
labeling (`smart_degen`, `renowned`/KOL, `sniper`, `bundler`, `rat_trader`, plus per-wallet
`portfolio stats` with realized PnL/win-rate/avg-holding-period) — an externally-maintained
classifier we never had to build ourselves, which is exactly the kind of *genuinely new
data* §10's closing note said was needed (as opposed to a new cut of `score`/`top10_pct`/
`haircut_bps`, all closed dead ends).

**Setup**: `gmgn-cli` (npm) installed globally, `GMGN_API_KEY` stored in
`~/.config/gmgn/.env` (outside the repo, `chmod 600` — never in project `.env`). New helper
`deploy/ssm-psql.sh` runs ad-hoc SQL against the prod box via SSM
(`aws ssm send-command` + poll, same box/pattern as `analyze-tp.sh`) for pulling trade
history without a local DB.

### Sample

333 live closed positions (up from 221 at the time §1–10 were written — more trading since):
125 `trailing` (win), 107 `stop_loss`, 63 rug (`rug_liquidity`+`rug_sim`+
`recon_missing_balance`+`exit_unsellable`), 38 other (`time_decay`/`kill`).

### First pass — wrong, caught before it mattered

First attempt used `token traders --tag smart_degen/renowned` (cumulative, all-time counts
on the token). Result was backwards: `stop_loss` showed *more* smart-money presence
(avg 0.75) than `win` (0.16) or `rug` (0.14). **The operator caught the bug before this was
taken seriously**: cumulative counts include wallets that started holding *after* our
position closed — a token we stop-loss out of in minutes can run for hours/days afterward
and attract smart money long after we're gone, while a real rug attracts nobody, ever,
smart or not. This is pure post-exit lookahead bias, not a signal about anything knowable
at entry time. Same *class* of mistake as §5/§7a's original errors, caught faster this time
because the operator asked the right question before it got built into anything.

### Corrected methodology — point-in-time only

`token traders` (no `--tag` filter, `--limit 100`) returns every trader with a
`start_holding_at` timestamp and a `tags` array in one call. Filtered to wallets where
`start_holding_at <= our own opened_at` — i.e. only counting a wallet as "present" if it
was already holding by the time we entered, the only version of this that could ever gate
a real entry decision. One call per token (weight 5) instead of two tag-filtered calls,
which also happened to fix a bad rate-limit-driven stall in the first batch (workers stuck
in retry backoff under `-P 3` concurrency with a lower per-token call count went from
~0.19 tokens/sec to a clean run of all 333 in under 3 minutes at `-P 2`).

| bucket | n | early buyers (avg) | any `smart_degen` early buyer | any `renowned` |
|---|---|---|---|---|
| win (trailing) | 125 | 16.0 | **4.0%** (5) | 0% |
| stop_loss | 107 | 33.3 | **15.9%** (17) | 0% |
| rug | 63 | 35.9 | **3.2%** (2) | 0% |

**`renowned` (KOL) never appears as an early buyer on any of the 333 tokens.** These are
$500–2k microcaps at entry; KOLs structurally don't touch them this early on this chain.
Drop that dimension — it's empty, not just unlucky.

**`smart_degen` does NOT separate win from rug** (Fisher's exact p=1.0, 4.0% vs 3.2% —
identical). It DOES separate `stop_loss` from both (win-vs-stop_loss p=0.0028,
rug-vs-stop_loss p=0.0111) — real at these counts, not a fluke. Read: GMGN's smart-money
wallets tend to buy tokens with just enough real early momentum to not be an instant rug,
but that momentum doesn't reliably continue — they show up disproportionately in the
tokens that fade into stop_loss, not the ones that keep running (win) or die outright
(rug). This is *not* "smart money predicts winners." It's closer to a weak, noisy
"avoids-total-deadness" tell that doesn't discriminate the thing we actually care about.

### Net-WETH trade-off (the check that killed §5, §7a, §10)

Rejecting every entry with an early `smart_degen` buyer present:

- Avoids: −0.0158 WETH (stop_loss) + −0.0040 WETH (rug) = **−0.0198 WETH avoided**
- Gives up: **+0.0123 WETH** of trailing profit (5 winning trades)
- Net: **+0.0075 WETH** — small, but positive, in the direction that matters, for the
  first time since the deployer blocklist (§7).
- Keeps 94.8% of trailing-winner profit — just under the "≥95%" bar §10 set as the
  success criterion, not clearly past it.

### Verdict: promising, not proven — do not ship yet

Real, statistically non-trivial (Fisher exact, not a fragile z-test on tiny counts), and
for the first time net-positive on the trade-off test. But:

- **Single continuous 333-trade window**, not the independent-sample discipline §6/§7 used
  (full 8,087-token population + separate out-of-sample check against live trades). This
  is one sample, not two.
- **Tiny absolute WETH** (+0.0075 over ~2 days) — directionally right, not yet
  economically meaningful on its own.
- **Just short of the 95% keep-winners bar**, not clearly past it.
- **Mechanism is unintuitive** ("reject if smart money already got in" is an entry veto,
  not a copy-buy signal) — worth remembering if this gets reframed as a copy-trading
  strategy: naive "follow smart money into a token" is not what this data supports. What
  it weakly supports is the opposite: smart-money presence pre-entry is a *stop_loss*
  tell, not a buy tell.

**Not yet acted on** — no code changes from this section. Next step (from "How to resume"
above) is either a second independent window to cross-validate, or a paper-mode-only pilot
of the veto before trusting it with capital.

## Key numbers to remember

- 221 live closed trades, net +0.018 WETH, 42.5% win rate, median trade slightly
  negative.
- Biggest loss source: `stop_loss` at −0.083 WETH (46.5% of all losses) — bigger than
  ANY individual rug category (`rug_liquidity` 24.2%, `rug_sim` 11.2%), only roughly ties
  when all rug/honeypot categories are summed (47.3%). Deployer/buyer forensics (§7/§7a)
  don't apply to it — there's no bad actor behind a token that just never got real
  buying interest. **§10: investigated and closed negative** — no entry-time threshold
  on `top10_pct`/`haircut_bps` fixes this without giving back more trailing profit than
  the stop_loss losses it would avoid. Not fixable with currently-computed features.
- Anything that ever ran ≥1.5x from entry was profitable; anything that didn't, lost
  money — the exit engine works, entries don't.
- Score is flat (~62) within our own traded sample but real (55.7 → 37.3,
  `ran`→`died`) across the full 8,087-token labeled universe — selection bias, not a
  dead signal.
- `top10_pct` and `haircut_bps` are cleaner discriminators than score itself at full
  population scale, **but §10 found they're saturated the same way score is once
  restricted to our own gate-passed trades** — no cheap score-formula reweight fixes
  stop_loss; all three "reweight/refilter with existing features" attempts (score itself,
  buyer velocity in §5, top10/haircut in §10) are now closed dead ends.
- Frenzy guard (buyer velocity cap): wrong conclusion from a small, selection-biased
  sample; disabled by default now.
- Deployer reputation: real, validated out-of-sample, only explains ~10% of rug losses
  today but compounds going forward. **Implemented this session** (uncommitted) as a
  live, self-growing blocklist keyed on `positions.close_reason` (not the disabled
  outcomes tracker) — see §7's "Implemented" subsection and "Code state".
- Outcomes tracker (`died`/`rugged`/`survived`/`ran` labels) is disabled going forward
  (RPC + resim cost) — 8,087 labels is a fixed historical snapshot, not growing. Only 20
  of our own 221 live trades have a label. Anything needing labels to keep working on new
  tokens must use `positions.close_reason` instead.
- No public mempool on this chain — front-running defense/offense is not a category
  here.
- **§11**: GMGN's `smart_degen` wallet tag, checked point-in-time (early-buyer presence
  before our own entry, 333 live trades) does NOT separate win from rug (identical ~3-4%
  rate) but DOES flag `stop_loss` specifically (15.9% vs ~3-4%, real at p<0.01). Net-WETH
  trade-off of a reject-on-presence filter is small but positive (+0.0075 WETH) — the
  first candidate to pass that test since the deployer blocklist, but on one sample only;
  not yet cross-validated or acted on. `renowned`/KOL tag never appears at these microcap
  sizes — a dead dimension on this chain, drop it.
- **§12**: Mined the entry fingerprint of GMGN's top-performing Robinhood-chain wallets
  (roster of 20 durable, deduped, non-clone traders — see
  `research/gmgn-copytrade/`). Key finding: the roster is **not one strategy** — it splits
  ~55/45 into two distinct archetypes by how old the token is when they buy ("early
  sniper" <15min vs "late/momentum" >6h), and treating them as one average would have
  been wrong. Within the early-sniper cluster (the one comparable to our own bot): 51% of
  buys land in the 5k-20k MC band (74% under 20k combined), median entry timing ~68s
  post-launch, dominant launchpads pons (46%) and flap (20%). We currently have **no MC
  gate and don't even record entry MC** — only an age gate (`ENTRY_MAX_AGE_SECS`) and a
  staleness multiple gate (`ENTRY_MAX_MULTIPLE`). Not yet compared against our own actual
  entry-MC distribution (needs a supply/price join we haven't built) — see priority #1
  above for the next step.
- **§13**: Reconstructed entry MC for all 626 closed positions, but the first pass mixed
  293 paper-mode trades with 333 real live trades — **retracted after the operator caught
  it**. The live-only (n=333) re-analysis found a different shape: a `20k-50k` MC "sweet
  spot" (61.3% win rate vs 32.5% for everything else, p=1.6×10⁻⁶), not a monotonic
  `<5k`-floor effect. Confound-checked (time, size, hold-time all clean) and confirmed the
  `<5k`-floor idea from the first pass was directionally right but its WETH stakes were
  wildly inflated by the paper contamination (−0.0045 WETH live-only vs the originally
  reported −0.566). **Gate mechanism shipped in code but left disabled** — the current
  recommendation is **not** to enable it: the live-only sample's total net profit is only
  +0.039 WETH, too thin for any hard MC gate to be worth the winner-WETH it would forfeit
  (a `20k-50k`-only gate would give up 61.6% of winner-WETH for +0.011 WETH net). See §13's
  "Revised recommendation" subsection for what to do next (accumulate more live-only data;
  consider a sizing tilt instead of a hard gate). Full 8,087-token population check to rule
  out score dropping high-MC winners independently is still scoped but not run.

## 13. Our own entry-MC distribution: a real, strong, immediately actionable filter (2026-07-15)

Follow-up to §12's "not yet done" item. Reconstructed entry MC for all 626 of our own
closed positions (not the 221/333-trade windows used in §10/§11 — this is every closed
trade in the DB as of this session) and cross-tabbed against outcome. **This did not need
the GMGN roster at all in the end — it's a self-contained finding from our own trade log.**

### Method

- `positions.entry_price_weth` (already recorded, point-in-time, no lookahead) × each
  token's `total_supply` (from `gmgn-cli token info`, static/immutable per token, so also
  not lookahead — supply at any later query time equals supply at entry time for a
  standard ERC-20) = `entry_mc_weth`.
- GMGN's `token info` returns `price: 0` for WETH itself (it's the quote currency, no
  USD oracle in that payload) so there's no direct WETH→USD conversion available from the
  API. Worked around it by taking the *implied* WETH/USD rate from the §12 roster's own
  buy records (`cost_usd / quote_amount_weth` across ~2,000 samples) — tight distribution,
  median $1,878, p10–p90 $1,771–$1,931, consistent with a fairly stable rate over the same
  ~3-day window our trades span. Used that single constant only to relabel MC bands in
  familiar USD terms; the underlying comparison is really WETH-denominated.
- Pulled all 626 rows from prod via `ssm-psql.sh`, batched at `LIMIT 150` per call — AWS
  SSM's `get-command-invocation` silently truncates `StandardOutputContent` past a size
  threshold (observed failure at `LIMIT 250`/~197 rows in; confirmed clean at 150/page)
  with no error, just a literal `"--output truncated--"` string appended mid-JSON/CSV.
  Anyone re-running this: always verify row counts and re-parse with `csv.reader` (not
  naive `.split(',')` — one `close_reason` value contains an embedded comma) rather than
  trusting a page "looked done."
- Checked for a time confound first (bands concentrated in different days would explain
  the gradient by "the bot got better/worse over time," not by MC): first/median/last
  timestamp per band are all within the same ~3-day window, no band is time-isolated.
  Not a confound.

### Result (ORIGINAL PASS — SUPERSEDED, see correction below)

Clean, monotonic net-WETH gradient by entry MC band, all 626 trades:

| MC band | n | win rate | net WETH | mean/trade |
|---|---|---|---|---|
| `<5k` | 144 | 20.8% | **−0.5662** | −0.00393 |
| `5k–20k` | 193 | 33.2% | +0.3381 | +0.00175 |
| `20k–50k` | 167 | 55.7% | +0.5609 | +0.00336 |
| `50k–100k` | 100 | 58.0% | +0.5582 | +0.00558 |
| `100k–500k` | 22 | 40.9% | +0.0289 | +0.00131 (small n, noisy) |

`<5k` win rate vs `>=20k` combined win rate (20.8% vs 55.4%, n=144 vs n=289): two-proportion
z-test z=6.82, p≈9×10⁻¹².

**This table is WRONG and superseded — kept here only so the correction below is
legible.** It mixes 293 `paper`-mode positions (ids 1–293) with 333 real `live` positions
(ids 294–626). Paper fills are simulated (no real slippage, no MEV, no wallet/gas friction,
and — critically — used a larger default position size than live trading settled into), so
mixing them in materially overstates both the effect size and the WETH magnitude below. The
operator caught this, not a self-check in this doc — see the correction.

### CORRECTION (2026-07-15, same session): live-only re-analysis changes the conclusion

Restricting to the 333 real `live` positions only (`WHERE mode = 'live'`, verified against
the DB: `min(id)=294, max(id)=626`, exactly matching the paper→live cutover) gives a
materially different picture:

| MC band | n | win rate | net WETH | mean ROI% | median ROI% |
|---|---|---|---|---|---|
| `<5k` | 63 | 27.0% | −0.0045 | −7.8% | −41.9% |
| `5k-20k` | 112 | 33.0% | +0.0017 | +4.7% | −41.0% |
| `20k-50k` | 93 | **61.3%** | **+0.0500** | **+47.6%** | **+59.3%** |
| `50k-100k` | 55 | 41.8% | +0.0079 | +2.4% | **−46.5%** |
| `>=100k` | 10 | 10.0% | −0.0161 | −71.8% | −87.5% |

What changed vs. the paper-contaminated table above:

- **`<5k` is still directionally bad but the WETH magnitude was wildly inflated.** Live-only
  net is −0.0045 (not −0.566) — the effect is real in direction (worse win rate, deeply
  negative median ROI) but the *stakes* are tiny given how small live position sizes
  actually are.
- **`50k-100k`, previously reported as a second "good, robust" band, does not hold up on
  live-only data at all.** Median ROI is −46.5% — the typical trade there loses. Its earlier
  positive read was a paper-trade artifact (paper mode ran mostly on the earlier days and
  used larger position sizes, which dominated the WETH-sum when mixed in).
- **`>=100k` is confirmed bad, more severely than before** (10% win rate, median ROI −87.5%,
  though n=10 is small).
- **The real, live-only shape is a *sweet spot* at `20k-50k` specifically — not "MC floor,
  higher is better."** This is a different kind of gate than the floor-only one already
  implemented in code (see below) — it implies wanting a ceiling too, not just a floor.

**Robustness checks on the live-only cut** (same discipline as before — confound checks
first):
- **Time**: all bands span the same window, medians all within ~30 minutes of each other
  (no band is time-isolated). Not a confound.
- **Position size**: avg size per band 0.00153–0.00240 WETH, close enough not to be driving
  the result.
- **Hold time**: `20k-50k`'s median hold (194s) is mid-pack, not the longest or shortest —
  it isn't winning by holding longer. `<5k`/`50k-100k`/`>=100k` actually hold *longer* on
  average (748s/780s/891s mean) and still underperform.
- **Close-reason mix**: `20k-50k` is 58% `trailing` exits (protecting real profit) — a
  different composition from every other band. `>=100k` is almost entirely `stop_loss`/
  `exit_unsellable`/`recon_missing_balance` (all bad outcomes, though n=10).
- **Significance**: `20k-50k` (61.3% win, n=93) vs everything else combined (32.5% win,
  n=240): z=4.80, **p=1.58×10⁻⁶**. Real, not a small-n artifact.

**But the trade-off that actually matters — and why this is NOT being shipped as a gate
change today:** total net profit across all 333 live trades is only **+0.039 WETH**. The
live edge so far is razor-thin. Restricting entries to *only* `20k-50k` would forfeit
**61.6%** of total winner-WETH (+0.097 of +0.253) to move net profit from +0.039 to +0.050
— a gain of just **+0.011 WETH** for discarding roughly two-thirds of trade volume. The
underlying pattern (`20k-50k` is meaningfully better per-trade) is statistically real, but
hard-gating around it right now would trade a large amount of volume for a small absolute
gain, given how little total edge there currently is to protect. This is a genuinely
different conclusion from "ship the `<5k` floor" — see the revised recommendation below.

### The important nuance — this contradicts §12's raw fingerprint, and that's the point

§12 found GMGN's early-sniper wallets concentrate 74% of their buys *under* 20k MC and do
well there. Our own live-only data says `<20k` (especially `<5k`) is directionally worse
for us, and the `20k-50k` window specifically is where our edge shows up. This is still
consistent with **the roster having a rug-avoidance skill/tool we don't have**, which lets
them harvest the early/cheap window profitably while we largely can't (though on live-only
data the size of our own disadvantage there is much smaller than first thought — see the
correction above). Copying their raw MC band without their filtering ability would still
mean taking on exposure we're currently not equipped to manage well. The directional
takeaway from "replicate, don't copy" still holds — **skew our own MC exposure away from
the cheapest/freshest tokens, not toward matching their band** — but the live-only data
argues for a narrower, more cautious version of that than originally proposed (see the
revised recommendation below).

### Score vs. MC: checked, not redundant

Before implementing, checked whether `score` already captures this (it would make the new
gate redundant, or worse, mean we're about to double-penalize the same failure mode).
`score_token`'s formula (`scoring.rs`) has **zero market-cap/size-related terms** — every
input is a behavioral/shape metric (`unique_buyers`, `distinct_funding_sources`,
`buy_count`/`sell_count` ratio, `top10_pct`, `liquidity_growing`,
`pool_supply_pct_at_gate`). Empirically confirmed on our own 373 scored trades with both
fields recorded: Pearson r(MC, score) = 0.198 raw, 0.145 on log(MC); mean score is flat at
60.6–63.0 across every MC band including `<5k`. Not redundant — score is structurally
blind to size, which is plausibly *why* it doesn't catch the `<5k` rug risk: buyer-velocity
and buy/sell-ratio metrics are easy to spike with a handful of wash trades when the
absolute denominators are tiny, exactly the size regime where that risk concentrates. The
two gates should stack (different failure modes), not substitute for each other.

### Implemented (code, uncommitted) — 2026-07-15

- **Migration `0013_entry_mc.sql`**: `launches.total_supply` (fetched once via RPC right
  after a launch passes the gate — `chain::token_total_supply`, static ERC-20 property, 18
  decimals assumed like everywhere else in this codebase) + `positions.entry_mc_weth` +
  `pending_entries.mc_weth` (so a confirm-mode approval doesn't lose the value between
  proposal and approval — mirrors `entry_score`/`entry_funding_sources`'s migration `0007`
  pattern exactly).
- **`chain::token_total_supply`**: one RPC call (`totalSupply()`), converted to whole-token
  units. Deliberately WETH-denominated everywhere downstream, not USD — this chain's WETH
  has no on-chain USD oracle (`token info` returns `price: 0` for WETH itself, it's the
  quote currency), so gating in USD terms would mean re-introducing the implied-rate
  workaround this analysis only used for offline labeling. `~2.7 WETH` is the WETH-equivalent
  of the `$5k` cutoff at the $1,878 implied rate found above.
- **`execution::entry`**: `EntryInputs.mc_weth: Option<f64>` + `EntryParams.min_mc_weth:
  f64` (`0.0` disables, same convention as `entry_max_buyers_per_min`) + a tail-guard in
  `decide_entry` — skips with `"thin: market cap below floor (rug-density risk)"` only when
  `mc_weth` is known AND below the floor; missing MC data never vetoes (same convention as
  the missing-baseline `entry_multiple` case). 4 new unit tests: disabled-by-default,
  below-floor rejects, exactly-at-floor enters, missing-data doesn't veto.
- **`Config.entry_min_mc_weth`** (env `ENTRY_MIN_MC_WETH`): **disabled by default (`0.0`)**
  — ships inert, same posture as every other unvalidated candidate in this doc. The
  `.env.example` comment still lists `2.7` (the `<5k`-equivalent) as a reference value from
  the original (paper-contaminated) pass — **do not treat that as a live recommendation**;
  see the revised recommendation below, which does not currently endorse enabling this gate
  at all.
- **Threaded through the pipeline**: `pipeline::run` fetches `total_supply` once per
  launch (best-effort — RPC failure just means the gate skips for that launch, never
  blocks), computes `mc_weth = last_price_weth * total_supply` at each checkpoint, and
  passes it to `decide_entry` and on into `propose_entry`/`live_enter`/`paper_enter` so
  it's recorded on the resulting position regardless of exec mode. **This closes the loop
  §13 opened**: future validation of this finding reads `positions.entry_mc_weth` directly
  instead of repeating the `total_supply` backfill this analysis needed.
- **Not implemented**: only the `<5k` floor is recommended for the pilot value; the gate
  mechanism itself is a single continuous threshold, so raising it later (see the staged
  plan below) is a config change, not a code change.

### Full-population check (not yet run) — closing the "is score dropping hidden winners" gap

The score-vs-MC redundancy check above used our own 373 trades — necessarily
selection-biased (every one of them already passed the score gate). It rules out
*redundancy*, but doesn't fully answer whether the `score >= 55` gate is rejecting
would-have-been-good trades that a lower score with a healthy MC could have caught. §6
already validated score's population-level power (`ran` 55.7 vs `died` 37.3 mean, 8,087
labeled outcomes) — real, but doesn't cut by MC. To close that gap fully:

1. **Pull `token_address` + `score` + outcome label for the full 8,087-row labeled
   universe** (already sitting in `scores` JOIN `outcomes`, no new data collection needed
   — see §6's query for the join shape).
2. **Fetch `total_supply` for all ~8,087 tokens** via `gmgn-cli token info` (same script
   pattern as `fetch_our_supplies.py`, ~35-40 min at 4 workers based on this session's
   626-token timing) and reconstruct `mc_weth` the same way (needs each token's price at
   its *scored* checkpoint, not just launch — check whether `scores` already has a
   price-bearing field, or whether this needs the swap-derived `launch_price_weth`
   baseline as a stand-in; if neither is precise enough, this step needs a design decision
   before running, not just execution).
3. **Cross-tab**: for tokens with `score < 55` (rejected by the current gate), split by MC
   band and check the `ran` rate in each. If `<55`-score tokens with MC `>= 20k` (or
   whatever band the pilot settles on) show a materially higher `ran` rate than `<55`-score
   tokens under `20k`, that's evidence the gate is dropping recoverable winners specifically
   in the low-MC region — the opposite problem from §13's finding, and it would argue for
   an "OR" gate (`score >= 55` OR `mc >= floor AND score >= some lower bar`) rather than the
   simple AND-gate this session shipped.
4. **If no such pocket exists** (rejected-low-score tokens are bad regardless of MC), that
   confirms the current AND-gate structure (score gate, then independently the MC floor)
   is the right shape and this check can be marked closed-negative like §10.

Scoped as a follow-up, not a blocker for the pilot above — the `<5k` MC-floor finding is
strong enough on its own gate-passed population to justify shipping and monitoring while
this runs.

### Revised recommendation (2026-07-15, post-correction): do not enable the gate yet

The paper-contaminated pass above argued for shipping `ENTRY_MIN_MC_WETH=2.7` as a
near-immediate action. **That recommendation is retracted.** The live-only numbers change
both *what* the pattern looks like (a `20k-50k` sweet spot, not a monotonic floor) and *how
much it's worth acting on* (the entire live-only sample's net profit is +0.039 WETH across
333 trades — there just isn't much edge yet for a hard gate to meaningfully protect, and the
one gate shape that would capture the real signal — narrow to `20k-50k` — forfeits 61.6% of
winner-WETH for a +0.011 WETH improvement). Concretely:

1. **Do not enable `ENTRY_MIN_MC_WETH` right now**, in any value. The code/schema/plumbing
   from this session stays in (it's inert by default and correctly records `entry_mc_weth`
   going forward regardless), but there is currently no MC-based entry rule that clears the
   bar this doc has used everywhere else: large effect size AND high confidence AND
   low-enough forfeit cost AND large-enough absolute stakes to be worth the volume given up.
   The `20k-50k` sweet spot clears the first two comfortably (p=1.6e-6) but fails the last
   two decisively.
2. **Let `positions.entry_mc_weth` accumulate on its own** (it's now populated on every new
   live position regardless of any gate) until there's a meaningfully larger live-only
   sample — at least another ~300-500 live trades — before revisiting. The current n=93 in
   the best band is enough to clear a significance test but not enough to trust a hard
   cutoff on 61%+ of volume.
3. **If revisited, consider a sizing tilt instead of a hard gate first.** Given the pattern
   is "one band clearly better, not just a floor," a softer lever — e.g. sizing up positions
   opened in the `20k-50k` band and/or sizing down (not to zero) elsewhere — captures some of
   the signal without forfeiting the majority of trade volume outright. This hasn't been
   analyzed in this doc yet; it's a candidate for the next pass, not a conclusion.
4. **Never treat `20k-50k`, `<5k`, or any other band boundary found in this doc as validated
   for a forward-looking threshold based on a single historical window** — that's true of
   every number in this section, live-only or not. Re-run the same battery (confounds,
   hold-time, ROI% mean+median, significance, winner-forfeit trade-off) on fresh data before
   changing any config value away from disabled.

## 14. TP1-continuation add: does hitting TP1 predict further continuation? (2026-07-15)

Prompted by an operator question: once a position hits TP1 (2x, the ladder's first rung),
is there a case for scaling *into* it before TP2 (3x) rather than only trimming? Checked
against live trade history before building anything.

### What the live data (n=338 closed live positions) says

Grouped by the final `ladder_stage` reached (0 = never hit TP1, 1 = hit TP1 only, 2 = hit
TP1 and TP2):

| stage | n | % | net WETH (bucket) | avg peak multiple |
|---|---|---|---|---|
| 0 | 200 | 59.2% | −0.209 | 1.34x |
| 1 | 79 | 23.4% | +0.102 | 2.42x |
| 2 | 59 | 17.5% | +0.146 | 4.50x |

Of the 138 positions that ever cleared TP1, **59 (42.8%) went on to also clear TP2**,
averaging a 4.5x peak. Close-reason breakdown for everything past TP1:

| stage | close reason | n | mean net |
|---|---|---|---|
| 1 | `trailing` | 72 (91%) | +0.00138 |
| 1 | `rug_liquidity`/`rug_sim` | 5 (6%) | ~−0.0006 |
| 2 | `trailing` | 54 (92%) | +0.00257 |
| 2 | `rug_liquidity`/`rug_sim` | 2 (3%) | ~+0.0002 |

**Once a position clears TP1, it almost never dies to a rug — it dies to its own trailing
stop after running further.** The failure mode this idea would need to worry about (an
instant dump right after the 2x print) is empirically rare (~5%) and small when it happens.
TP1 is a real continuation signal in this data, not noise.

### Why the existing exit-ladder mechanics make this safe to build on

`Store::add_to_position` (built for the unrelated T+2-5min confirmation-add, Task 4.2)
already deliberately does NOT touch `entry_price_weth` when folding in an add — the TP
ladder's thresholds and the stop-loss stay anchored to the *original* entry, not a blended
average. The trailing stop, once armed, is computed off `peak_price` (which reflects the
whole position, add included). So an add-in tranche bought at the TP1 print inherits the
same trailing-stop protection as the original tranche once it arms — no new exit-threshold
code was needed, only a new trigger + sizing rule.

### Implemented (code, uncommitted) — 2026-07-15

- **`execution::manager::{Tp1AddParams, decide_tp1_add}`**: a pure function, co-located with
  `decide_exit` and unit-tested the same way. Fires once, gated on `next_stage == 1` inside
  the `SellPortion` handling (the 0->1 ladder transition is inherently one-shot — no extra
  state needed since `ladder_stage` only ever increases).
- **Self-funded sizing, deliberately**: the add is sized as `tp1_add_reinvest_pct` of the
  TP1 rung's *own* realized WETH proceeds, not fresh capital. Enabling this can never push
  total capital at risk above what the position already had before TP1 fired — worst case
  it gives back today's realized profit on that one rung, which matters given how thin the
  live edge currently is (§13: +0.039 WETH/333 trades).
- **A ceiling guard** (`tp1_add_max_entry_mult`, default `2.7`): skip the add once price has
  already run past 70% of the way from TP1 (2.0x) to TP2 (3.0x) — otherwise the added
  tranche has almost no room to earn its own profit before TP2 sells it right back out.
- **`Config.tp1_add_reinvest_pct`** (env `TP1_ADD_REINVEST_PCT`): code default is `0.0`
  (disabled) — but **enabled directly in production** via `docker-compose.yml`
  (`TP1_ADD_REINVEST_PCT=0.5`, `TP1_ADD_MAX_ENTRY_MULT=2.7`), same mechanism as the entry-MC
  gate's `2.7` default. This was an explicit operator call made *without* the paper-mode
  pilot recommended below — accepted deliberately because the self-funded design bounds the
  downside to "give back today's TP1 profit on that rung," not "more capital at risk than
  the position already had."
- **`PositionEvent::Tp1Add`**: new broadcast event, mirrors `ConfirmAdd`'s shape.
- **Refactor, no behavior change**: factored the confirmation-add's inline buy-execution +
  order-recording code into a shared `do_buy` helper (mirrors the existing `do_sell`), now
  used by both the confirmation-add and TP1-add paths.

### Skipped, on purpose, at the operator's call

1. **The paper-mode pilot this doc would normally require first.** This is genuinely new
   trading behavior (a position can now grow after de-risking), not a data-only finding
   like §13 — the live/paper distinction this doc has otherwise insisted on throughout (see
   §13's correction) is being set aside here specifically because the self-funding structure
   caps the blast radius of being wrong.
2. **A proper counterfactual backtest.** This session's data answers "does TP1 predict
   continuation" (yes) but not "does adding capital at TP1 actually improve net PnL vs. not
   adding" — those are different questions, and only the first was checked. A real backtest
   would need to simulate what price the add-in tranche would have realized given the
   ladder's own historical exit points, not just observe that stage-1 positions were
   profitable in aggregate.
3. **`tp1_add_reinvest_pct`/`tp1_add_max_entry_mult` are unvalidated starting values**
   (50%/2.7x), not fit to data. **First thing to check once live data accumulates**:
   re-run this section's whole battery (§13-style: confounds, hold-time, ROI% mean+median,
   significance, winner-forfeit trade-off) specifically on the subset of positions that
   received a `Tp1Add` — does the added tranche's own realized return justify having taken
   it, or is this quietly dragging on net PnL despite the bounded-downside framing above.
