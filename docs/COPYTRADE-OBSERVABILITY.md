# Copytrade Observability Runbook

_Baseline established 2026-07-27. Update this document when the leader roster,
copy gates, route resolver, or V4 simulation changes materially._

This runbook separates three questions that are easy to conflate:

1. Did the watcher see a leader transaction?
2. If it saw it, why did it decline to copy it?
3. Would the leader's realised outcome have survived our actual entry price?

Leader PnL is evidence about flow quality, **not** a projection of our own PnL.
The leader's size, fill, exit timing, and quote asset can differ from ours.

## Validated findings

### Detection coverage is high; missed entries are not the current priority

GMGN activity was matched to `leader_trades.tx_hash` for the enabled-leader
watch window, starting at `leaders.added_at`. This avoids both false positives
from trades before a leader was monitored and false negatives from tokens that
never entered our database.

| Measure | Baseline |
| --- | ---: |
| Leader buy transactions compared | 183 |
| Buy transactions not recorded | 10 (5%) |
| Missed closed-round-trip leader ROI | -12.5% |
| Caught closed-round-trip leader ROI | +44.7% |

The NEO/PENGUZILLA entry was a genuine miss. It was a `circus` bonding-curve
purchase: native ETH in and PENGUZILLA out, but no V2, V3, or V4 `Swap` log.
The classifier intentionally requires swap evidence for its native-ETH fallback
to avoid treating claims, airdrops, vesting releases, and bridge payouts as
buys. It therefore dropped the buy. The later V3 sells were recorded normally.

This is a real launchpad-detection gap, but the measured missed sample is
negative as a group. Do not prioritise a launchpad adapter over validated
execution and observability work without new evidence.

### `price_gap` is protecting the live strategy

The gate rejects a buy when our simulated entry price exceeds the leader's
average fill price by more than `max_revm_price_gap_bps` (currently 2,500 bps).
The rejected sample initially looked suspicious because every rejected
simulation was above the leader's fill.

Receipt-level V3 `Swap` data disproved the hypothesis that this was only the
leader's own price impact:

| Benchmark | Mean simulated premium | Median | Above 2,500 bps |
| --- | ---: | ---: | ---: |
| Leader average fill | +45.5% | +45.8% | 15 / 15 |
| Post-swap pool spot | +38.0% | +40.5% | 11 / 15 |

The leader's own impact explains roughly seven percentage points, not the
observed ~45-point difference. REVM predictions also matched actual copied
fills closely; copied entries averaged a +4.1% premium over the leader, while
the rejected sample averaged +45.5%.

**Operational decision:** do not loosen the 2,500 bps `price_gap` threshold
based on leader PnL. A leader's +54% result can collapse to roughly +6% gross
after entering 45.5% higher, before gas, slippage, and exit risk.

### V4 live-execution opportunity is promising but not yet measurable

The `v4_execution_unsupported` bucket contains leader flow with positive
realised outcomes, but it does not yet establish that a follower could enter
profitably. The current data has a hard observability limitation:

| V4 buys | Valid simulated price | No valid simulated price |
| ---: | ---: | ---: |
| 59 | 0 usable | 54 without a price; 5 pre-fix invalid prices |

The five invalid records were created before the 2026-07-27 #789 fix. They
simulated a wrong pool and reported absurd values around `5e8 WETH/token` with
single-digit haircuts. They must not be used to size the V4 opportunity.

**Operational decision:** keep V4 live execution disabled. Accumulate valid
post-fix V4 simulation data before deciding whether C1-C4 is justified.

## Invalidated hypotheses

Do not use these claims in decisions or future documentation:

- “We are systematically missing the best launchpad winners.” The first
  conclusion came from hand-picked orphan sells. Transaction-level GMGN matching
  found high detection coverage and negative realised outcomes in the missed
  sample.
- “`price_gap` is a bad comparison and should be loosened.” Comparing against
  post-swap spot reduced, but did not eliminate, the premium; actual fills
  confirm the simulation is useful.
- “58% of buys are missed.” This was a measurement artifact caused by SSM
  truncating query output, not a watcher result.

## Data-integrity safeguard: SSM result truncation

AWS SSM `GetCommandInvocation.StandardOutputContent` truncates at 24 KB and
appends `--output truncated--` rather than failing. An early analysis returned
209 of 418 transaction hashes and incorrectly implied 58% detection loss.

`deploy/ssm-psql.sh` now compresses query output before it crosses SSM and
fails if the truncation marker remains. Treat any earlier broad query through
the old helper as untrusted unless it was re-run.

## Monitoring

Run the following checks daily for enabled leaders. Use a shorter cadence when
changing the watcher, resolver, simulation, or leader roster.

### 1. Leader-buy detection coverage

Use `research/gmgn-copytrade/measure_missed_entries.py`.

Compare GMGN activity to `leader_trades.tx_hash` from each leader's `added_at`
until now. Review:

- overall unmatched-buy percentage;
- unmatched buys over the leader's configured `min_buy_weth`;
- a leader with no recorded buys despite relevant GMGN activity;
- a new launchpad or quote asset among unmatched entries.

**Alert/review threshold:** unmatched buys exceed 10% overall, or a single
enabled leader has an unmatched buy above its configured minimum.

Response:

1. Verify GMGN pagination and the watch window.
2. Inspect the transaction receipt for a V2/V3/V4 swap event, WETH movement,
   native value, and token transfer direction.
3. Classify the gap as launchpad/no-swap, unsupported quote asset, websocket
   delivery, classifier, or storage failure.
4. Do not relax the native-ETH swap-evidence guard without a venue-specific
   classifier; doing so would turn claims and bridge payouts into false buys.

### 2. V4 simulation health

For V4 leader buys, monitor counts by `gate_reason`, the proportion with
`our_revm_price_weth`, and the ratio of simulated price to leader price.

**Alert/review thresholds:**

- valid V4 simulated-price coverage below 90%;
- any finite simulated/leader price ratio above 100x or below 0.01x;
- any `v4_sim_error`, `v4_pool_key_unresolved`, or `v4_multi_hop` increase
  following a deployment;
- a changed distribution of quote currencies or pool-key failures.

Response:

1. Verify route JSON contains the intended token and a matching `PoolKey`.
2. Confirm the V4 pool is single-hop and native-ETH quoted, where supported.
3. Treat bad prices as telemetry defects, not as evidence to loosen execution
   gates or enable V4 live trades.
4. Preserve the transaction hash and receipt for regression coverage.

### 3. Price-gap health

Monitor simulated premium over leader fill separately for copied and
`price_gap`-rejected buys:

```text
100 * (our_revm_price_weth - leader_price_weth) / leader_price_weth
```

Also compare predicted versus actual fill on opened positions.

**Review threshold:** simulation error versus actual fill drifts materially
from the current near-zero baseline, or copied buys begin clustering close to
the 2,500 bps ceiling.

Response:

1. Inspect route confidence and venue distribution.
2. Compare the leader receipt's post-swap V3 spot price with the simulation.
3. Diagnose stale state, route extraction, decimal conversion, or execution
   latency before changing the `price_gap` threshold.

### 4. Live strategy outcomes

Track closed live positions using `weth_out - size_weth_in`, alongside entry
premium and gate reason.

Current baseline: 446 closed live positions, +0.04562 WETH realised on 0.7072
WETH deployed (+6.5% ROI); 174 were profitable.

Review any material drop in realised ROI together with:

- average entry premium;
- simulated-versus-actual fill error;
- latency to simulation;
- gate-reason distribution;
- route venue and confidence.

## V4 execution readiness gate

Do not begin C1-C4 merely because the leaders made money in V4. Begin the V4
live-executor work only after all of the following are true:

1. At least 30 post-#789 V4 buys have valid, plausibly-scaled simulation prices.
2. V4 simulated-entry premiums are reported against both leader average fill and
   post-swap pool spot.
3. The V4 premium distribution is close enough to the copied V3 baseline to
   leave room for gas, fees, and exit slippage.
4. V4 route resolution, token-to-PoolKey validation, and multi-hop rejection
   remain healthy under the monitoring thresholds above.
5. The executor design includes a hard kill switch, bounded spend, explicit
   hook policy, and a paper/shadow validation phase before live capital.

## Reproducible analyses

Run from the repository root:

```bash
python3 research/gmgn-copytrade/measure_missed_entries.py --json /tmp/copytrade-measurement.json
python3 research/gmgn-copytrade/gate_opportunity_cost.py --json /tmp/copytrade-measurement.json
python3 research/gmgn-copytrade/diagnose_price_gap.py
python3 research/gmgn-copytrade/verify_missed.py <TOKEN_ADDRESS> --leader <LEADER_ADDRESS>
```

These scripts query production through `deploy/ssm-psql.sh`, GMGN CLI, and (for
receipt diagnostics) the configured production RPC. They are investigative
tools, not continuous alerting. Do not run them automatically at high
frequency without setting an explicit API/RPC budget.
