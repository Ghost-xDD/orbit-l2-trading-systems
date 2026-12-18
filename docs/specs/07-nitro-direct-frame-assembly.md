# Mirror N1 — Direct feed frame-assembly findings (2026-08-26)

**Act:** III (26–30 August 2026). Raw Nitro broadcast on the Ohio box, then the move into `use2-az2`. This file is the measurement and place record.

Measured on the Ohio Desk B box (`<ec2-instance-id>`, us-east-2a, c7g.xlarge) with a
stdlib raw-TLS WebSocket probe (`/tmp/frame_probe.py` on the box, also at `/tmp` on the
laptop). The probe timestamps every TLS record as it is decrypted, so per sealed-block frame
it sees what `tokio-tungstenite` hides behind `Message::Text`: first byte → last byte.
Live `mirror-detect` was untouched throughout (0 restarts, no feed errors, Direct rows flowing).

## 1. What a Direct frame is

Standard `/ws/direct/{token}` sends the **raw Nitro broadcast envelope**, not the decoded
`items` layout in BlockRazor's docs sample:

```
version, messages[1]: sequenceNumber, message.message.header{kind=3, sender, blockNumber(L1), timestamp, ...},
message.message.l2Msg (base64, ~97% of bytes), delayedMessagesRead, blockHash, signatureV2, blockMetadata=null
```

Consequences:

- No decoded `from`. ECDSA recovery stays on the fire path. "Fire on feed `from`" is not available.
- `header.blockNumber` is the parent-chain block (identical across consecutive sequences); the L2
  height comes from `sequenceNumber`.
- A streaming parser would have to stream base64 → batch items, not JSON fields.

## 2. Frame assembly (first TLS record → last), 1,090 frames

Server sends 4 KB TLS records back to back (intra-record gap ~40 µs when unstalled).

| frame size | share | p50      | p90     | p99     | max     |
| ---------- | ----- | -------- | ------- | ------- | ------- |
| < 16 KB    | 66%   | 25–56 µs | 77 µs   | 120 µs  | 132 µs  |
| 16–32 KB   | 25%   | 0.10 ms  | 0.69 ms | 1.29 ms | 1.57 ms |
| 32–64 KB   | 8%    | 0.74 ms  | 1.79 ms | 2.44 ms | 2.69 ms |
| 64–128 KB  | 1.2%  | 2.74 ms  | 5.53 ms | 6.17 ms | 6.25 ms |

Quiet blocks hide nothing. **Busy blocks hide 1–6 ms before `arrival_unix_ns` is stamped.**

The distribution is bimodal at equal size: the same ~60 KB frame lands in ~185 µs (line rate,
~330 KB/ms) or in 2–2.7 ms with a **single 0.9–2.1 ms stall** ≈ one RTT (TCP RTT to the
feeder is ~1.6 ms). That is sender-side congestion-window behaviour after the ~100 ms idle
between blocks, not bandwidth. Nothing on our box changes it.

## 3. Two sockets on one token (what a second socket would buy)

2 sockets for 120 s, 1,063 sequences seen on both. Gain of first-complete over socket 0:

|                       | p50   | p90     | p99     | max     |
| --------------------- | ----- | ------- | ------- | ------- |
| all frames            | 36 µs | 104 µs  | 1.17 ms | 5.29 ms |
| ≥ 32 KB frames (n=66) | 45 µs | 1.37 ms | —       | 5.29 ms |

The other socket wins by > 200 µs on **6%** of frames. A real tail lever — but see §4.

## 4. BlockRazor connection policy: one socket per token

Every extra socket on the Direct token (with or without 20 s pings, alone or in pairs) was
closed by the server at **~108 s**; the live socket kept the token. So a second Direct socket
requires a second Direct subscription. The Ultra token on the box (`/var/lib/mirror/ultra.token`)
returns **HTTP 401** — expired. There is no free second feed.

Do not run a second socket on the live token for more than a probe; if the policy ever flips to
"close the oldest", it would take the live feed down.

## 5. Engine after `recv()` (tape, fired rows, n=59)

`detect_ns` p10/p50/p90/p99/max = 218 / 351 / 619 / 883 / 938 µs. `send_wait_ns` ≈ 110–117 µs
on every fire (parked `mpsc::recv_timeout` wake-up on the send thread; a `live.rs` guard test
pins that design — changing it to spin/yield is an operator call, worth ~0.1 ms per fire).

## 6. Shipped (committed; **placed 2026-08-26 03:15 UTC together with 105f3ba, see §6f**)

`feat/mirror-n1-desk-b` **e728b92** — `recover_claimed()`: live-frame claimed ECDSA now runs on
the rayon pool (indexed collect, block order and `claim_index` unchanged; serial under 3
payloads). Before, the live path recovered claimed txs one by one: 10–20 router-bound txs on a
busy block N = 1–2 ms before `detect_txs` could fire. Tests: `recover_claimed_matches_serial_in_block_order`

- 19 recover/detect lib tests green; `phase2_guards` 9/9; binary builds. Full lib: 832 pass,
  same 5 pre-existing `leader_40e56_30d.jsonl` NotFound failures as before the change.

Place is the operator's call (`deploy/mirror-desk-b-place-detect.py`). Verify after place:
`detect_ns` p90 on fired rows should drop on frames with ≥ 10 claimed txs; `claim_index` /
tape order unchanged.

## 6b. Who the N+1 horde is

ae9a's lag behind each rostered leader (`research/dune/out/ae9a_leader_matches.json`): N+1 on
90–96 % of matches, **same block on 0–6 %**. Against `694f` it is same-block **81 %** — so 694f
and ae9a are peers on the same block-N signal, not leader/copier. The "fixed cohort of 9–12
N+1 copiers" in the ae9a design is Direct-class feed reactors like us. No pre-sequencing view,
Timeboost off. The idx race is FCFS inside N+1 among wallets that all see block N at ~T+30 ms;
**~1 ms of edge is decisive every time.** That is the whole "advantage".

## 6c. AZ survey (2026-08-26, one t4g.nano per AZ, terminated after)

TCP-connect and full HTTPS round trip (`eth_sendRawTransaction`-only RPC behind **istio-envoy**;
the `-32601` reply comes from the Nitro node, so HTTPS = full path to the sequencer process).
Min / p50, ms. NLB nodes labelled by last octet.

| from                    | feeder TCP      | best seq node: TCP     | best seq node: HTTPS                 | est. one-way feed+POST |
| ----------------------- | --------------- | ---------------------- | ------------------------------------ | ---------------------- |
| **use2-az1** (live box) | 0.83 / 0.86     | node .34: 0.84 / 1.46  | 1.26 / 1.94                          | **1.05 / 1.40**        |
| **use2-az2**            | **0.22 / 0.23** | node .43: 0.72 / 0.96  | 1.11 / 1.20 (node .196: 1.09 / 1.39) | **0.66 / 0.72**        |
| **use2-az3**            | 0.40 / 0.44     | node .196: 0.81 / 1.00 | **0.88 / 1.16**                      | **0.64 / 0.80**        |

The direct Nitro feeder is in **use2-az2**. The sequencer's best ingress is reachable at ~0.9–1.1 ms
RTT from az2/az3 vs 1.26 from az1. The move into **use2-az2** (`<subnet-id>`)
saves ~0.4 ms per fire at min and ~0.6–0.7 ms at p50, with the tightest tails; az3 is equal at
min but has heavier tails on two of three nodes. Nano NICs add jitter. The box that moved is a
c7g. Migration was an AMI/snapshot into az2 (EBS is AZ-bound). Done in §6d.

## 6d. Box moved to use2-az2 (2026-08-26 02:34 UTC) — **new instance `<ec2-instance-id>`**

Operator-authorized (no open bags; book 3 rows / 0 open). Sequence: `systemctl stop + disable
mirror-detect` on the old box → stop instance → AMI `am<ec2-instance-id>` (snapshot
`<snapshot-id>`, 8 min) → `run-instances` c7g.xlarge in `<subnet-id>`
(us-east-2b / use2-az2), same SG `<security-group-id>`, same profile `radar-prod-profile`,
IMDSv2 required, gp3 16 GB, no user-data → verified state dir (book, 2.6 GB tape, env 10 keys,
roster), chrony on Amazon Time Sync, dash + sleeper-feed active → `systemctl enable --now
mirror-detect`. First frames immediately; 0 restarts, no feed drops; first fill 3 min in at N+1.

|                                   | old box (use2-az1)  | new box (use2-az2)                                    |
| --------------------------------- | ------------------- | ----------------------------------------------------- |
| feeder TCP RTT min / p50          | 0.83 / 0.86 ms      | **0.21 / 0.24 ms**                                    |
| best sequencer node TCP min / p50 | .34: 0.84 / 1.46 ms | .43: 0.76 / 0.98 ms (detect picked .196: 0.83 / 1.11) |

**Old instance `<ec2-instance-id>` is STOPPED, not terminated** — tagged `mirror-desk-b-ohio-az1-old`
/ `rollback-standby-2026-08-26`, detect _disabled_ on it. Rollback = stop detect on the new box,
start the old instance, `systemctl enable --now mirror-detect` there. Never run both. Delete the
old instance + AMI/snapshot once az2 has a week of clean tape. **Use `MIRROR_INSTANCE=<ec2-instance-id>`
from now on; every older handoff still names the az1 id.** Laptop dash tunnel
`~/Library/Application Support/mirror/dashboard-b-ohio-tunnel.sh` was still targeting the
stopped az1 id (`TargetNotConnected`, local `:8792` dead). Repointed to
`<ec2-instance-id>` and kickstarted `<local-launchd-service>` on
2026-08-26 03:20 UTC; on-box `mirror-dash` was never down.

Housekeeping found on the way: a stray tape-scan `python3` from an SSM command that hit its 60 s
timeout was still running with 7.3 GB RSS on the 8 GB box (SSM does not kill timed-out children).
Killed. Keep SSM tape scans to `tail -n` + `grep -F` and under the timeout.

## 6e. Rank among same-token reactors (the metric that matters)

`research/idx_rank_census.py` runs on the box.
Per `OurFill`: our idx in the block, same-token txs ahead of us, and rank = ahead + 1.
**idx 1 in every Nitro block is the ArbOS internal tx** (`from`/`to` `0x000…`), so the first
user slot is idx 2 and "idx 1" is never a goal.

Grade on the `use2-az2` box (40 fills, leaders 1c66 / 05c17 on GMGN): **38 at N+1, 2 at N+2.**

- **first same-token reactor 68 %, top-2 78 %; rank p50 = 1, p90 = 3.** That is the front of the copier queue. N+1 is the normal landing, not the exception.
- absolute idx p50 = 12. Nearly all of that is unrelated flow (for example idx 22/28 with zero same-token txs ahead). Absolute idx is noise. The race that matters is same-token rank.
- every same-token loss is to a **2–3 wallet burst with identical calldata** (1092/1092, 996×3, 1412×3, 580/580, 1348/1348 bytes) through fat routers. One operator, several wallets, about 1 ms ahead as a group. We do not land inside a burst. Their calldata is 1092–1412 B, so the "compact `curve.buy` lands earlier" hypothesis is dead. It is path latency.
- the two N+2 fills sat at idx 2 of N+2. They are the tail: a missed cut, not the book. The 0.6–0.7 ms `use2-az2` edge and the hedged POST are what keep the other 38 inside N+1.

## 6f. Hedged POST + socket pool — committed `105f3ba`, **placed 2026-08-26 03:15 UTC (with e728b92)**

Placed binary: clean `git archive 105f3ba` → Docker linux/arm64 rust:1-bookworm → sha
`22e0353f4600d118…`; on-box backup `/opt/radar/mirror/mirror-detect.pre-20260826-0314`
(sha `db409746178d0140…`, the binary that ran since the az2 move). Book had 1 fully-sold row,
no open bag. Post-place: active, `NRestarts=0`, no panic/error, tape advancing, detect holds
**one warm socket each to NLB `.43` and `.196`** (the two best-RTT nodes from az2) — the pool
and hedge are live. Rollback: `systemctl stop mirror-detect && install -m755
/opt/radar/mirror/mirror-detect.pre-20260826-0314 /opt/radar/mirror/mirror-detect &&
systemctl start mirror-detect` (or `MIRROR_SEQUENCER_HEDGE=1` in `mirror.env` to switch only
the hedge off and keep the pool + parallel ECDSA).

Worktree `.worktrees/mirror-n1-desk-b`, on top of `e728b92` (parallel ECDSA, placed in the same cut).
`send.rs` / `seq_http.rs`, 8 new tests + 3 in `seq_http`; lib suite 843 pass, same 5
pre-existing `leader_40e56_30d.jsonl` fixture failures as before.

What changed on the fire path (`DualPath::post_raw`):

1. `SeqSlot` (one socket, one mutex held through the whole 80–160 ms reply) → `SeqPool`
   (`ranked` NLB nodes + `idle` keep-alive sockets, one in-flight request per socket). A buy
   fire no longer queues behind an exit sell that is still waiting on its reply, and vice
   versa. Lock is held only to take/return a socket.
2. Primary write to `ranked[0]` → exec POST spawned → **identical bytes to `ranked[1]`** →
   hedge reply read off-thread, primary reply on the send thread → merge: `sequencer_ok =
either`, `t_seq_done_ns = earliest accept`, `seq_peer` = primary node, new tape fields
   `seq_hedge_peer` / `seq_hedge_ok`. Same nonce, so the sequencer can include exactly one copy.
3. `warm()` (boot + 15 s idle tick) ranks all A records by connect+ping RTT **off-lock**
   (`MIRROR_SEQUENCER_PIN` first if set; the box has no pin), keeps one pinged idle socket per
   hedged node, drops dead/surplus ones. The hedge socket is **never opened on the fire path**:
   if it is missing the fire goes out unhedged and `warm()` replaces it.
4. Dead idle socket (server closed while idle → EOF before any byte): resend once on a fresh
   socket while the hedge is already in flight. Previously that was a silently lost fire.
5. `MIRROR_SEQUENCER_HEDGE` — default 2, `1` switches the hedge off, max 3.

Verified on the box (2026-08-26 ~03:00 UTC, throwaway sockets, nothing placed):

- Ingress keeps HTTP/1.1 sockets alive with **no `Connection` header** on all three nodes
  (.196 / .43 / .34); a second request on the same socket is answered. The pool's retain rule
  (2xx, no `Connection: close`) matches.
- A duplicate of a **mined** raw tx (our newest fill, 469 B) POSTed to .43 and .196 at once:
  both `HTTP 200` + JSON-RPC error `nonce too low: address 0x55ed…, tx: 3357 state: 3358`.
  That is exactly the hedge-loser shape: socket stays healthy, `seq_hedge_ok=false`, merged
  result unaffected. The two nodes answered the same request at **2.4 ms vs 5.1 ms** — the
  per-node jitter the hedge is there to cover.

What to read after ~20 fills (tape rows with `seq_hedge_peer` set) —

- `seq_hedge_ok=false` with `sequencer_ok=true` on nearly every row = working as designed.
- `seq_hedge_ok=true` with the primary rejected = the hedge rescued a fire; count these.
- `seq_hedge_ok=null` = hedge reply later than the 25 ms join window; harmless (the socket
  is still returned) but if frequent, the nodes are not answering both copies at the same seal.
- `t_seq_done_ns − t_seq_write_ns` p50 should not move; the min should drop toward the faster
  node. Judge idx by the §6e census, never by absolute idx.

## 7. Where this leaves the idx budget (Direct, no new spend)

Controllable after block N is broadcast: assembly p50 ~50–80 µs (busy: 1–6 ms) + queue ~10 µs

- detect 0.35–0.9 ms + hand-off 0.11 ms + sequencer one-way ~0.5 ms. Everything we can still
  shave without a second token:

| lever                                         | measured size                                                                              | status                                                                                   |
| --------------------------------------------- | ------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------- |
| parallel claimed ECDSA                        | −0.1…0.4 ms on busy blocks                                                                 | **placed 2026-08-26 03:15 UTC** (e728b92, §6f)                                           |
| send-thread spin/yield instead of parked recv | −0.1 ms every fire                                                                         | needs guard-test change; operator decision                                               |
| streaming base64→batch reader                 | part of the 1–6 ms on the 10% busiest frames, only when the leader's tx precedes the stall | big build; expected ≈ half the assembly on those frames                                  |
| second Direct token, first-complete-wins      | −0.2…5 ms on 6% of frames                                                                  | blocked: 1 socket/token, Ultra token expired                                             |
| move box to use2-az2                          | −0.4 ms min, −0.6…0.7 ms p50 per fire (§6c)                                                | **done 2026-08-26 (§6d)**; graded in §6e                                                 |
| hedge POST to 2 NLB nodes + pool fix          | node jitter min→p50 is 0.3–0.6 ms (same request answered 2.4 vs 5.1 ms by two nodes, §6f)  | **placed 2026-08-26 03:15 UTC** (105f3ba, §6f); judge by tape `seq_hedge_*` + §6e census |

A wallet consistently ~10 ms ahead (Ultra-class head start) is not reachable with any of these.

## 8. Detect fast path — laptop stage bench (2026-08-26)

Laptop stage bench on branch `feat/mirror-n1-desk-b`. Apple M4 Pro, arm64, `cargo test --release --lib bench_ -- --ignored --nocapture`. Ratios transfer to Graviton3; absolutes do not (recover_one is 17.8 µs here vs ~80 µs on the box, ≈4.5×).

### Before (bench module only, on top of 105f3ba)

```
bench_peek_backends payloads_per_block=23
peek_call x block (current)                      p50_us=    18.9 p90_us=    19.3 p99_us=    30.1 min_us=    18.0 n=2000
bench_fire_path_stages n=500 payloads_per_block=23
split_claimed (every payload)                    p50_us=    19.0 p90_us=    20.4 p99_us=    30.5 min_us=    18.0 n=500
recover_claimed (1 tx, serial arm)               p50_us=    17.8 p90_us=    19.4 p99_us=    35.6 min_us=    17.2 n=500
detect_txs WouldFire (decode+encode+sign)        p50_us=    42.4 p90_us=    45.8 p99_us=    71.8 min_us=    41.0 n=500
hand_off try_send                                p50_us=     0.0 p90_us=     0.1 p99_us=     0.3 min_us=     0.0 n=500
sign_call (current)                              p50_us=    40.2 p90_us=    42.1 p99_us=    60.1 min_us=    35.1 n=2000
```

Reading: `detect_txs` on a WouldFire is 42 µs of which the alloy/k256 `sign_call` is 40 µs — decode + ABI encode + claim + tape is ~2 µs, so a pre-encoded calldata template would save ~1 µs. Scaled by the recover ratio, the k256 sign is ~160–180 µs on the box: about half of the 351 µs `detect_ns` p50. `peek_call` is ~0.8 µs per payload (23-payload fixture); a 100-payload block pays ~80 µs here, ~2× that on the box.

### After Task 2 (libsecp256k1 signing, byte-identical to alloy — 203-case identity test)

```
sign_call alloy/k256 (fallback path)             p50_us=    39.6 p90_us=    41.0 p99_us=    55.5 min_us=    35.1 n=2000
sign_call libsecp256k1 (default)                 p50_us=    16.3 p90_us=    16.8 p99_us=    26.8 min_us=    14.3 n=2000
detect_txs WouldFire (decode+encode+sign)        p50_us=    18.9 p90_us=    20.3 p99_us=    32.6 min_us=    17.3 n=500
```

Sign 2.4× faster; `detect_txs` on a WouldFire 42.4 → 18.9 µs here (≈ −90…−100 µs on the box at the 4.5× ratio).

### After Task 3 (RLP-walker `peek_call`, `decode_2718` fallback — equal on every fixture payload)

```
peek x block: decode_2718 (slow)                 p50_us=    18.8 p90_us=    19.2 p99_us=    27.5 min_us=    16.2 n=2000
peek x block: rlp walker (default)               p50_us=     0.3 p90_us=     0.4 p99_us=     0.5 min_us=     0.2 n=2000
split_claimed (every payload)                    p50_us=     0.5 p90_us=     0.5 p99_us=     1.2 min_us=     0.4 n=500
```

~60× per block (0.8 µs → ~13 ns per payload). On the box a 100-payload block drops from ~150–200 µs of peeking to a few µs — this is the busy-block tail lever.

### Task 6 skipped: detect_txs residual 6.1 µs

Gate: Task 1 `detect_txs` p50 42.4 µs − Task 2 `sign_call` libsecp 16.3 µs − 20 µs decode = 6.1 µs < 40 µs. Encode-once / hash-from-signer trims are below noise; `prepare_buy` left as-is.

### After (all tasks)

```
bench_peek_backends payloads_per_block=23
peek x block: decode_2718 (slow)                 p50_us=    18.7 p90_us=    19.1 p99_us=    27.1 min_us=    17.8 n=2000
peek x block: rlp walker (default)               p50_us=     0.3 p90_us=     0.4 p99_us=     0.5 min_us=     0.3 n=2000
bench_fire_path_stages n=500 payloads_per_block=23
split_claimed (every payload)                    p50_us=     0.5 p90_us=     0.6 p99_us=     1.2 min_us=     0.4 n=500
recover_claimed (1 tx, serial arm)               p50_us=    17.8 p90_us=    18.1 p99_us=    28.8 min_us=    17.0 n=500
detect_txs WouldFire (decode+encode+sign)        p50_us=    18.9 p90_us=    19.6 p99_us=    35.3 min_us=    18.2 n=500
hand_off try_send                                p50_us=     0.0 p90_us=     0.0 p99_us=     0.3 min_us=     0.0 n=500
sign_call alloy/k256 (fallback path)             p50_us=    40.1 p90_us=    41.2 p99_us=    68.2 min_us=    38.9 n=2000
sign_call libsecp256k1 (default)                 p50_us=    16.4 p90_us=    17.0 p99_us=    38.3 min_us=    16.0 n=2000
```

| stage                      | before p50 | after p50 | before p99 | after p99 |
| -------------------------- | ---------- | --------- | ---------- | --------- |
| sign_call                  | 40.2 µs    | 16.4 µs   | 60.1 µs    | 38.3 µs   |
| peek x block (23 payloads) | 18.9 µs    | 0.3 µs    | 30.1 µs    | 0.5 µs    |
| detect_txs WouldFire       | 42.4 µs    | 18.9 µs   | 71.8 µs    | 35.3 µs   |
| hand_off try_send          | 0.0 µs     | 0.0 µs    | 0.3 µs     | 0.3 µs    |

Laptop: sign 2.5×, peek ~60×, `detect_txs` −23.5 µs p50. `send_wait_ns` is only measurable on the box tape (`recv_after="spin"` rows).

### Placed 2026-08-26 04:46:38 UTC

Clean `git archive 6407d6f` → Docker linux/arm64 rust:1-bookworm → sha
`a1f7ea0c806de7415e3178d3ef14c1b18f759288706c337adb4060b65a9a8fea`. On-box backup
`/opt/radar/mirror/mirror-detect.pre-20260826-0447` = `22e0353f4600d118…` (hedge + parallel
ECDSA). Dirty leftover (`encode.rs` test, `cached_base_fee_wei`) did not ship.

Post-place: `active`, pid **8659**, `NRestarts=0`, `swapper_caps pons_curve=true`, no panic.
`control` still `{"paused":false,"patched_copy":true}`. Env key names still the ten. Book
1 open / 1 pending, `next_nonce` 3379. Tape advancing. First DualPath after restart was
`recv_after=warm` (`send_wait` 168 µs) — expected; spin needs a later armed fire
(`recv_after="spin"`). Judge `detect_ns` / `send_wait_ns` after ~20 fired rows.

Rollback: stop detect, install `mirror-detect.pre-20260826-0447`, start. Spin-only off:
`MIRROR_SEND_SPIN_MS=0` in `mirror.env` + restart.
