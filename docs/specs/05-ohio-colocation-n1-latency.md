# Mirror N+1 — Desk B in Ohio: N+1 entries and exits

Date: 2026-08-26
Act: III (26–30 August 2026). Virginia scoreboard, then the cutover onto the raw Nitro broadcast in Ohio.
Status: shipped that day. The Cloudflare `feed.mainnet` path stays about one block behind the seal. The raw Nitro broadcast from `us-east-2` is the path that put copies in N+1. Availability-zone placement and the graded index rank are in spec 07.
Scope: Desk B only. Desk A's box, binary, control file and region are untouched.

## 1. Problem

Copies land at N+2 with occasional N+1 and N+3. Desk A's last 30 fills:
4 × N+1, 23 × N+2, 3 × N+3. Desk B's two live fills: N+2 and N+3.

Measured 2026-08-26, before the cutover (box B, `<ec2-instance-id>`, us-east-1b, chrony
offset < 2 µs):

| Leg | Number | Method |
|---|---|---|
| Block time | ~100 ms (gap p10 26, p90 156) | Alchemy `eth_blockNumber` at 20 ms, 120 heads |
| Sequencer seal → relay arrival | ~150–200 ms median, p10 ~120, p90 ~300 | First-of-second relay arrival minus block header second, 60+ s windows, repeated |
| Relay → detect decode + sign | 2 ms (`detect_ns` 1.8–2.6 ms) | Tape, two live fills |
| POST one-way to sequencer | ~7 ms from us-east-1, ~1 ms from us-east-2 | TCP connect 13.6 ms vs 1.8 ms |
| Sequencer ack after POST | 79 ms and 149 ms | `t_seq_done − t_seq_write`; Nitro acks after sequencing |

The sequencer (`sequencer.mainnet.chain.robinhood.com`) resolves to AWS
us-east-2 (`3.136.x`, `3.141.x`, `3.142.x`) and accepts only
`eth_sendRawTransaction`. The feed and public RPC resolve to Cloudflare.
The sequencer hosts do not expose the native Nitro feed port. Cloudflare
returns 429 for a second direct feed socket from the same IP.

Ruled out as faster block sources: Alchemy WS `newHeads` (median 31 ms
behind the Nitro feed; independent path, so it wins ~10 % of blocks when
the feed hiccups); Alchemy HTTP polling (42 ms behind); any read on the
sequencer endpoint (write-only).

Simultaneous 70 s runs, direct feed from a throwaway us-east-2 instance vs
box B's relay: first-of-second arrival 185 ms vs 207 ms in one window,
139 ms (Ohio, earlier run) vs 237 ms (B, earlier run) in another. Region
saves 20–100 ms depending on the minute. The remaining ~100–150 ms is at
the feed origin and is the same for every follower of the public feed.

Consequence: with 100 ms blocks and the official feed 100–200 ms behind the
seal, the engine is not the bottleneck on that feed. N+1 needs feed lag +
2 ms + one-way POST to be under the next block gap. From us-east-1 that is
rare. From us-east-2, on the same Cloudflare feed, it is still roughly a
coin flip. The cutover that cleared the bar was the raw Nitro broadcast,
not another probe of `feed.mainnet`.

## 2. Goal and success metric

Maximize the share of Desk B fills that land at N+1, entries and exits,
measured on chain.

### 2.1 Benchmark: a GMGN copy bot (measured 2026-08-26)

Leader `0x3a1345bc81e8479438234826f52e885f6817e4ef`, GMGN bot
`0xc29c89429fbfaa49ea8d6bf80136ac417c8b7792`. Method: Alchemy
`alchemy_getAssetTransfers` (erc20, last 6 000 transfers per address);
a leader buy/sell of token T is matched to the bot's nearest buy/sell of
T within 30 blocks; delta = bot block − leader block.

| Window | Entries N+1 / N+2 / N+3+ | Exits N+1 / N+2 / N+3+ |
|---|---|---|
| All (598 / 681 matched) | 62.5 % / 29.3 % / ~6 % | 68.0 % / 26.6 % / ~5 % |
| Blocks > 50 M (350 / 366) | 53.1 % / 38.0 % / ~7 % | 56.8 % / 36.3 % / ~7 % |
| Blocks > 54 M (38 / 83) | 76.3 % / 15.8 % / ~5 % | 84.3 % / 12.0 % / ~4 % |

N+1 as the norm is achievable on this chain today. Target for Desk B:
**≥ 55 % N+1 on entries and exits**, N+3+ under 10 %.

### 2.2 Metric and how it is read

Both entries and exits are graded **on chain** with the same script
(`deploy/mirror-delta.py`, the GMGN script pointed at B's swapper), so no
detect change is required to measure. `entry_delta` on `OurFill` remains
the live cross-check.

### 2.3 Decision rule

The official feed is the baseline, not the destination. If Desk B's N+1
share on `feed.mainnet` is below the GMGN benchmark, leave that feed and
read the raw Nitro broadcast from the Ohio box. Do not retarget the desk
to N+2. The availability-zone move inside Ohio is spec 07.

## 3. Approaches considered

1. Engine-only work (decide/fire/DualPath). Rejected: on the official feed
   the engine is 2 ms of a 150–200 ms problem.
2. Move B to us-east-2 and switch the read path to the raw Nitro broadcast.
   **Chosen.** Drops the 7 ms POST leg and the Cloudflare relay lag together.
3. Stay on the Cloudflare relay and only change region. Rejected: §9 shows
   that relay still about one block behind the seal from Ohio.
4. Stay in us-east-1 and only change the feed. Rejected: still pays the
   7 ms POST leg.

## 4. Architecture

Nothing changes in `decide`, `fire`, signing, or `DualPath`.

### 4.1 Box location

New EC2 for Desk B in **us-east-2**: t4g.small, AL2023 arm64
(`am<ec2-instance-id>` at time of writing, resolve fresh at launch),
instance profile `radar-prod-profile`, default VPC
`vpc-001e161bebc068d16`, IMDSv2 required. Installed with
`deploy/mirror-box-install.sh` exactly as the current runbook. Same
`hot-b.key`, same swapper, same `roster_e90c_dust.json`, same
`mirror.env`. Laptop tunnel on **8792 → Ohio:8790**; the existing 8791 →
old B tunnel stays during overlap.

Detect reads the EOA's pending nonce from exec at boot
(`mirror-detect.rs`, `nonce_ready`), so probe transactions need no manual
nonce bookkeeping as long as detect starts after the probe.

### 4.2 Feed

Detect on Desk B reads the raw Nitro broadcast: a sequence number and a
base64 `l2Msg`, not Alchemy `eth_subscribe` and not the Cloudflare
`feed.mainnet` relay that §9 shows sitting a block behind the seal. The
sleeper desk can keep its relay. The copy path does not.

### 4.3 Detect changes (deferred; not on the measurement path)

Neither change below is needed to run or grade the Ohio window. They
are follow-ups once the window has answered the region question. The
operator pauses manually at 20 fills for the two measurement windows.

**`exit_delta`.**
- `Position.leader_exit_block: Option<u64>` (`serde(default)`), set when a
  leader sell on the feed triggers our exit (`mirror_proportion` path),
  from the feed message's block number.
- `TapeRow.exit_delta: Option<i64>`, filled by the receipt sidecar when it
  tapes `OurExit` (`mirror-detect.rs` around the `pos.pending_exit`
  receipt branch, where `receipt_block` is already available):
  `receipt_block − leader_exit_block`.
- Timer, dump, and manual exits have no leader block and tape
  `exit_delta: null`.
- Dash (`dash.py`) shows `exit_delta` next to `entry_delta` in the hits
  table and the tape view.

**`entry_budget`.**
- `control.json` gains an optional integer `entry_budget`. Read on the same
  cadence as `paused` (`read_control_paused` gets a sibling
  `read_control_budget`; `ControlFlag` gains the value or a second atomic).
- Each `OurFill` decrements the budget. At 0, new entries tape
  `Skip(Budget)` (new `SkipReason`, hot-path visible like `Skip(Paused)`).
  Exits are never gated by the budget.
- When the budget is 0 and the book has no open positions, detect sets
  `shadow: true` in `state.json` and tapes one `BudgetExhausted` row.
  Manual `paused: true` still overrides at any time.
- Absent field = no budget = today's behavior. Desk A never writes the
  field.

## 5. Loop probe (optional; run only if the window result needs explaining)

The window itself is the measurement. The probe is kept as a diagnostic
for the case where B lands well below the GMGN benchmark and we need to
split feed lag from sequencer queue wait before spending on a feed.

`deploy/mirror-loop-probe.py` (runs on the box, reads `mirror.env` and
`hot-b.key`, never prints the key):

1. Connect to the local relay (`ws://127.0.0.1:9642/feed`) and stamp every
   message's arrival with sequence number.
2. For i in 1..5: sign a 0-value self-transfer at the EOA's pending nonce,
   POST to `MIRROR_SEQUENCER_HTTP`, stamp `t_post` and `t_ack`, then wait
   up to 10 s for the block containing the hash (receipt on exec gives the
   block; relay stamp gives `t_relay`).
3. Print per-tx `ack_wait = t_ack − t_post`, `feed_lag = t_relay − t_ack`,
   and the medians.

Nitro's sequencer acks after the tx is sequenced, so `feed_lag` is
measured with no clock assumption. Detect must be paused (not armed) while
the probe runs. If any tx gets no ack or its block never arrives on the
relay within 10 s, the probe aborts and the runbook does not arm.

Cost: 5 × gas at 0 value, dust.

## 6. Rollout

1. `deploy/mirror-delta.py` committed (the GMGN script, parameterised by
   leader and copier address) and re-run against the GMGN pair as the
   baseline row in section 9.
2. Launch and install the Ohio instance. Relay, dash, detect units.
   Tunnel 8792.
3. Freeze old B: `control.json {"paused":true}`, confirm `shadow:true`,
   stop `mirror-detect`. Hard gate: two detects with the same key must
   never both be armed.
4. Stage 0: detect paused; wait for the leader's next UR trade to tape
   `Skip(Paused)`.
5. Stage 1: unpause in shadow; expect `WouldFire`, `source: feed`,
   `detect_ns` ≈ 2 ms, `feed_lag` ≤ 0.
6. Stage 2: `shadow:false`, `paused:false`. At 20 entry fills the
   operator empties `size_by_asset` / `match_cap_by_asset` in
   `roster.json` (hot-reloaded): new entries tape `Skip(NoSizeForAsset)`
   while exits keep firing. `paused:true` only once the book is empty —
   `paused` also suppresses exits (`decide` returns `Skip(Paused)` before
   the sell branch), so pausing with open bags would strand them.
7. Grade: `mirror-delta.py <e90c> <B swapper>` for entries and exits;
   `entry_delta` on the tape as cross-check. Apply the section 2.3
   decision rule: if the official relay misses the §2.1 bar, the read
   path is the raw Nitro broadcast.
8. Decommission old B (terminate) only after the Ohio box has been healthy
   through the window.

## 7. Error handling and kill switches

- Relay stall (inter-block gap > 2 s) or two consecutive sequencer post
  errors: operator sets `paused: true`. No new mechanism.
- Malformed `entry_budget`: treated as no budget, taped once as
  `ControlParse` so the operator sees it. Budget never touches exits.
- Probe failure aborts the probe and leaves detect paused.
- Old B remains intact (paused, key on disk) until step 8; cutover is
  reversible by starting its detect again after stopping the Ohio detect.

## 8. Testing

Measurement path:
- `mirror-delta.py`: unit test of the matching/histogram on a fixed
  transfer fixture (leader buy at N, copier buys at N+1 and N+2, an
  unrelated token ignored, window edge at 30). Re-run against the GMGN
  pair must reproduce section 2.1 within rounding.

Deferred detect changes (section 4.3), when built — Rust:
- `exit_delta` = receipt block − `leader_exit_block` on `OurExit`; `null`
  when `leader_exit_block` is `None`.
- Book round-trips `leader_exit_block`; a `book.json` without the field
  loads.
- `entry_budget` decrements on `OurFill`; at 0 an entry decision becomes
  `Skip(Budget)` and is hot-path visible; an exit at 0 still fires; the
  shadow flip happens only when the book is empty; a `control.json`
  without the field leaves `paused`/`shadow` behavior identical to today.

Python:
- `test_dash.py`: `exit_delta` renders in hits and tape like
  `entry_delta`.
- `mirror-loop-probe.py`: unit test for the lag arithmetic on recorded
  stamps; a `--dry-run` that signs but does not post.

On the box: each stage has its expected tape rows written down before the
stage runs, as in the current runbook.

## 9. Results (2026-08-26, Ohio `<ec2-instance-id>`)

- GMGN benchmark, shorter window than §2.1: entries 56.7 % N+1, exits
  60.2 % N+1 over 471 / 497 matched pairs. **6 entries land at N+0**, in
  the leader's own block. No feed subscriber can do that. The bar is §2.1's
  full sample: 62.5 % of 598 entries and 68.0 % of 681 exits. The
  `blocks > 54M` slice (76.3 % / 84.3 %) is 38 entries and 83 exits, a
  recent streak, not the bar.
- Official feed from the Ohio box, before the cutover: 10 entry fills,
  N+1 30 %, N+2 60 %, N+3+ 10 %. That window missed the bar. It is why
  Desk B did not stay on `feed.mainnet`.
- Loop probe, blind (5 tx): `ack_wait` median 109 ms (52–218);
  POST → own block on relay 112–221 ms; feed block gap p50 99 / p90 157 ms.
  The sequencer ack is not a seal marker: twice the relay delivered our
  block before the ack (−8, −22 ms), so `feed_lag = t_relay − t_ack` is a
  noisy lower bound and is not reported as a number.
- Loop probe, fired on feed arrival (8 tx, 0.3–2.7 ms after block M
  lands, no decode): landed **M+1 ×1, M+2 ×6, M+3 ×1**. In the M+2 cases
  block M+1 reached the relay 49–97 ms after our POST, i.e. it was sealed
  or sealing when our tx arrived. The public Cloudflare feed runs about
  one block behind the seal. This is the ceiling for any copier still on
  that feed, at zero engine cost: ~15–30 % N+1.
- Engine cost measured on the fire path: `send_wait_ns` 20–316 µs; POST
  RTT ~1 ms. `warm_elapsed_ns` (20–31 ms) is the keep-alive, off-path.
  The engine is not why the official feed loses the block.
- Feed topology: `feed.mainnet.chain.robinhood.com` resolves to
  Cloudflare (`104.20.46.209`, `172.66.147.70`); `__cflb` cookies show
  several origin backends. Two simultaneous connections to it disagree by
  p10 −20 / p90 +30 ms with tails to 200–400 ms. Cloudflare returns 429
  above ~5 concurrent connections per IP. Fanning the relay out to 4
  upstreams does not close a ~100 ms deficit.
- **Decision, same day:** leave `feed.mainnet`. Read the raw Nitro
  broadcast from `us-east-2`. That is the path that put copies in the N+1
  window. N+2 is not the target. The `use2-az2` placement, the 351 µs
  detect path, and the graded book (38 of 40 fills at N+1, same-token
  rank p50 of 1) are [spec 07](./07-nitro-direct-frame-assembly.md).

## 10. Desk A isolation

A's box keeps its binary, control file, and region. Shared artifacts are
the repo and the S3 scratch bucket only. Binaries are placed by instance
ID; the plan targets the Ohio instance only. `entry_budget` is never
written to A's `control.json`.
