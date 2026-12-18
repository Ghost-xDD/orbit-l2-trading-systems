# Pons sleeper copy — Design

**Date:** 2026-08-22  
**Act:** II (1–25 August 2026). Last isolated desk before the Ohio cutover.
**Status:** Revised after live anti-snipe verification. Approved shape: detect / arm / tax-aware fire + dashboard. Fire ingest is local Nitro relay + CREATE2 + timestamp scheduler + send-raw (not `newHeads` + `getBlock`).  
**Not:** Instant leader copy. Not a bolt-on to existing crates. Do not start sniper / pump / dafc / desk / baton / pons-grad / radar compose.

## Goal

Copy the **Pons V2 sleeper deployer** when they buy their own token, at the first economically valid outsider entry: the first block whose timestamp is **launch timestamp + 1 second**, subject to a hard snipe-tax ceiling.

Hive session lead (Arb) prefunds EOAs ~0.09–0.11 ETH ~1h early. Those EOAs Across to themselves on Robinhood. A subset later calls `launchAndBuy`. That create+dev-buy is the fill we copy. Other wallets in the same spray buy existing tokens and transfer out — ignore those txs.

Public floor is **N+1**, but an ordinary outsider in the launch second pays the opening anti-snipe tax (currently 99%). The creator and explicit `snipeTaxExemptions[]` can buy tax-free in N+1; our wallet cannot add itself after launch. On the observed live config, the non-exempt tax decays to **618 bps at +1 second**, 19 bps at +2 seconds, then zero. Terms are owner-mutable and copied into each curve, so the process warm-polls and snapshots them rather than assuming these values forever.

## Non-goals (v1)

- Copying Instant `0x59a87bc1` / the 0.283 session lead.
- Same-block / mempool / `newPendingTransactions` (Nitro has no public gossip mempool).
- Trying to become tax-exempt, buying to an exempt recipient, or treating the allowlist as access for our wallet. Tax exemption is keyed to the token recipient; buying to their address gives them the tokens.
- Waiting for every allowlisted wallet to buy. The send is scheduled immediately from the launch timestamp.
- Fire via `newHeads` + `eth_getBlockByNumber(full)` while the relay is healthy (that is N+2+).
- Paying an RPC vendor for a “sequencer feed.” Alchemy/QN WS is JSON-RPC after re-execution, not the broadcast.
- Trailing stop, TP ladder, multi-hop size.
- Auto-rotating the Instant lead baton. Operator pastes the current funder.
- Docker compose. Sharing a process with any killed crate.

## Loop

1. **Detect** — pasted leader, on Arbitrum, native outs in `[0.065, 0.120]` ETH to an EOA (not LiFi). That dest calls LiFi `startBridgeTokensViaAcrossV4`, dest chain `4663`, receiver = self. Status Across-filled → **candidate** on Robinhood (same address). On leader paste and boot, backfill **6h default (dashboard `backfill_hours`, clamp 1-24)** so a spray that already landed still arms the pack.
2. **Arm** — candidates in that band are auto-armed. Dashboard can disarm one or pause the whole book. Armed means: if this EOA `launchAndBuy`s, we fire.
3. **Schedule** — local sequencer feed shows `launchAndBuy` from an armed EOA in block `N`, timestamp `T` → decode the allowlist, CREATE2 the token/curve, model the launch buy, and immediately schedule our curve buy for `T+1s`. Same-second curve flow updates the model but never delays the schedule.
4. **Fire** — just after the `T+1s` wall-clock boundary, require predicted snipe tax ≤700 bps and total entry haircut ≤900 bps, build a protected curve buy, and send. If the boundary is missed by more than 250 ms, skip instead of chasing.
5. **Exit** — default hold is 4 seconds from confirmed fill. Approval is prepared off the entry path. Curve sell is primary; graduated V4 is the mandatory fallback.

Classification is the method, not the fund size. Snipers in the spray never `launchAndBuy`, so they never fire.

## Layout

New repo-root project: `sleeper/`

```
sleeper/
  app.py              # process entry: hot loop + warm loop + HTTP
  detect.py           # Arb spray + Across confirm
  feed.py             # Nitro broadcast decode (l2Msg → signed txs)
  fire.py             # local feed → decode → CREATE2 → send-raw / sell
  pons.py             # Pons V2 addresses, selectors, CREATE2 pins, buy/sell calldata
  state.py            # single-writer JSON state under /var/lib/sleeper
  web.py              # FastAPI dashboard
  static/             # one HTML page
```

Host systemd on the AWS box (`<ec2-instance-id>`):

| Unit                   | Role                                                                                      |
| ---------------------- | ----------------------------------------------------------------------------------------- |
| `sleeper-feed.service` | Nitro **relay** only. Upstream public RH feed. Serves uncompressed `ws://127.0.0.1:9642`. |
| `sleeper.service`      | Python detect / arm / fire / dashboard. Reads the **local** feed.                         |

`sleeper.service` uses a dedicated mode-0600 `EnvironmentFile=/var/lib/sleeper/sleeper.env`. Do not load the shared `/opt/radar/.env`, which contains unrelated wallet keys. `SLEEPER_FEED_WS` defaults to `ws://127.0.0.1:9642/feed`.

Installer must not start killed crates (`desk-hopper`, `pons-grad`, `dormant-pump`, `dafc-hopper`, `instant-sniper`, empty root compose). Snapshot those names/`docker ps -a` status **before/after** and **exit 1 if any of them change**. A new named `sleeper-feed` container is allowed **only** if the relay cannot run as a host binary; prefer a host/binary unit so `docker ps -a` does not move. Never `docker compose`, never `deploy/deploy.sh`, never `systemctl start radar.service`. Bind the relay to **127.0.0.1**, not `0.0.0.0`.

Dashboard binds `127.0.0.1:8788` (port-forward via SSM). Not public.

## Chains and contracts

| Role                                                 | Value                                                                   |
| ---------------------------------------------------- | ----------------------------------------------------------------------- |
| Robinhood chain id                                   | `4663`                                                                  |
| Arbitrum chain id                                    | `42161`                                                                 |
| PonsV2LaunchAndBuy                                   | `0xe33e9e479df8802cb0866d5d05258bec4cf62948`                            |
| `launchAndBuy` selector                              | `0xf85f8e41`                                                            |
| Curve `buy(uint256,uint256,address)`                 | `0x59a87bc1`                                                            |
| Curve `sell(uint256,uint256,address)`                | `0xd04c6983`                                                            |
| Also treat as launch (no fire unless `launchAndBuy`) | `launchToken` on Pons V2 factory — **v1 fire is `launchAndBuy` only**   |
| LiFi Diamond Arb                                     | `0x1231deb6f5749ef6ce6943a275a1d3e7486f4eae`                            |
| Across integrator                                    | `jumper.exchange` (fingerprint, not a hard gate if dest/receiver match) |
| Sleeper arm band                                     | `[0.065, 0.120]` ETH                                                    |
| Public sequencer feed (relay upstream only)          | `wss://feed.mainnet.chain.robinhood.com`                                |
| Local feed (sleeper hot path)                        | `ws://127.0.0.1:9642/feed`                                              |
| Sequencer HTTP send                                  | `https://sequencer.mainnet.chain.robinhood.com` — **fallback only**     |

Warm path may use Blockscout HTTP for Arb spray / Across. **Fire must not wait on Blockscout.** Python must not connect to the public feed URL; only the relay does.

## Sequencer ingest (relay)

Robinhood publishes **one** sequencer broadcast. RPC vendors do not sell a faster copy of it. Production ingest is Offchain Labs’ Nitro feed relay (`offchainlabs/nitro-node`, entrypoint `relay`), not a Python client on the CDN socket.

Relay v1 on this box:

- `--chain.id=4663`
- `--node.feed.input.url=wss://feed.mainnet.chain.robinhood.com,wss://feed.mainnet.chain.robinhood.com` (two simultaneous sockets; dedup by sequence number)
- `--node.feed.output.addr=127.0.0.1` `--node.feed.output.port=9642`
- Pin a Nitro image/binary version. `Restart=always`. Independent of `sleeper.service`.

Two sockets from one NAT IP often pin to the same backend. That survives a single TCP/CDN drop; it is not multi-region HA. Do not add a second AWS region in v1.

Public long-lived WS **will** drop (CDN, edge rollouts). Treat reconnects as normal. Alert on **sustained** no-data / sequence stall, not on individual disconnects.

`sleeper.service` uses `Wants=sleeper-feed.service` and `After=sleeper-feed.service network-online.target`. It must stay alive when the relay fails so RPC fallback and the dashboard remain available; do not use `BindsTo`. Defaults: feed silence 5s → degraded/RPC fallback; sequence stall 15s → health alert; return to feed after two consecutive advancing sequences.

## Hot path (must not stall)

Own asyncio task. No dashboard request handling, no Across poll, no Telegram HTTP on this task (enqueue only). No `eth_getBlockByNumber`, no receipt, no sim, no `getLaunchedToken` / `eth_getLogs` on this tick.

On each local-feed message:

1. Decode each Nitro envelope into `FeedBatch {sequence, block_number, timestamp, ordered_txs}`. Dedup by sequence and persist a watermark. Never silently skip a fire-predicate tx during catchup; historical catchup may update state but must not send.
2. Continuously decode curve `buy` / `sell` calls for pending launches and fold them into the in-memory reserve model in feed order.
3. For each tx: `to == PonsV2LaunchAndBuy`, selector `0xf85f8e41`, and `from` in the armed set. Dedup durably by leader tx hash before any send.
4. Decode all `launchAndBuy` fields, including `quoteIn`, `recipient`, creator tax, and `snipeTaxExemptions[]`. Require config id 0, native/zero `pairToken`, non-empty name/symbol, and matching non-zero `expectedEconomics`. Unknown config/economics or poison addresses fail-close.
5. Token + curve: **CREATE2 from calldata only** using the live config-0 pins. Initialize the local reserve model and apply the creator's atomic launch buy exactly.
6. Snapshot the warm-polled snipe terms for this launch. Immediately create `pending_launch` with target wall time `T+1s+boundary_guard_ms` (default guard 25 ms) and deadline `T+1.25s`. Do not wait for allowlisted participation.
7. While the timer runs, same-second feed transactions update the model. At signing time require: master armed; candidate armed; no open/pending position; model trusted; predicted snipe tax ≤700 bps; total base+snipe+creator haircut ≤900 bps; enough ETH; and curve not near graduation.
8. Compute curve output with the contract's exact integer order, including fees, recipient tax, sellable-token clamp, and latest modelled reserves. Set rate-based `minTokensOut` from `slippage_pct`. A send accidentally sequenced in timestamp `T` must revert against `minOut`, not accept a 99% tax.
9. Sign locally with reserved nonce, chain id 4663, priority fee 0, and pinned gas. Send immediately so it can land in the first practical `T+1s` block.
10. Record tape: leader, sleeper, launch recipient, explicit allowlist, token, curve, sequence/block/timestamp, target boundary, predicted tax/fees/output, our hash, and `detect_source=feed`.

**Send:** exec RPC (Alchemy) first; sequencer HTTP only if exec send fails. Do not invert this on this box (sequencer HTTP 429s/drops). Receipt wait and nonce bump live on a **background** task after send.

One launch → one attempted buy. Shared feed/RPC dedup key is the leader tx hash. Persist `attempted` before broadcast. An ambiguous transport failure may rebroadcast the **identical raw transaction** to the fallback endpoint; never allocate a fresh nonce. Treat `already known` / `nonce too low` as reconcile-required, not permission to buy again.

**Paused** master switch: hot path still scans and writes tape as `skipped:paused`, does not send.

### Fallback when the relay has no upstream

If the local feed is silent for 5 seconds after having been healthy: crawl `latest-2` full transaction bodies through cheap/RH JSON-RPC, filtered to the launch helper + selector. Logs/new-head notifications alone do not contain the calldata needed for CREATE2. Tag `detect_source=rpc`. Feed and fallback share the attempted set. A fallback discovery after the `T+1.25s` entry deadline tapes `skipped:late`; it does not chase. Never use pending/mempool or Blockscout for fire.

## Allowlist law and live evidence

`snipeTaxExemptions[]` is a public opening-bundle roster and reserve-risk signal. It is not an entry confirmation and cannot grant our wallet access after launch.

- **Bundle launch (`len > 0`)** — schedule `T+1` immediately. Expect listed wallets to move reserves tax-free during timestamp `T`; update the model as those buys arrive, but never wait for all listed addresses.
- **Open launch (`len == 0`)** — schedule the same `T+1` send immediately and compete with the non-exempt pack at the first decayed-tax timestamp.

Verified 2026-08-22:

- TROBI launch `0x5cfa0cd8…8043`, block `48511318`, timestamp `18:26:12`: seven explicit exemptions. All seven bought tax-free in block `48511319` for **0.747 ETH total**, then the group sold around timestamp `18:26:18`.
- FlockFall launch `0x9294f67a…7837`, block `48462964`, timestamp `17:04:49`: empty explicit list. First outside buys landed in block `48462970`, timestamp `17:04:50`, and paid **618 bps** snipe tax plus the 1% base fee. The pack sold around `17:04:55`.

The allowlist improves quote/risk modelling. It must not delay the boundary timer. A sell seen on the public feed is post-execution and therefore diagnostic, not guaranteed ahead-of-dump protection.

## Warm path

Poll Arb leader `from` txs (WS if cheap, else HTTP ≤2s). Collect native outs in band to EOAs within a spray window (default 30s cluster). For each dest, watch until LiFi Across dest `4663` receiver=self or 6h TTL. On confirm, upsert candidate `{addr, arm_eth, across_ts, armed: true}`.

**Backfill on boot and whenever Leader is set.** Sleepers Across ~1h before `launchAndBuy`. Live-only watch would miss a pack that already hopped. On leader paste / process start, scan that leader’s Arb `from` txs for the last **`backfill_hours` (default 6)** (band, EOA dests). An **already-filled** Across (dest `4663`, receiver=self) is a candidate immediately — do not wait for a new LiFi tx. Then keep polling live.

If a sleeper already `launchAndBuy`d before we armed, that print is gone (the `T+1` entry window cannot rewind). Later launches from the rest of the pack still fire.

Include 0.07 sleeper destinations while continuing to exclude 0.283/0.291 leads and LiFi/sweep outs.

Seed: dashboard **Leader** field. Persist. No default Instant copy-allow list.

On Leader change, drop the previous swarm from the candidate table (not merely disarm). A same-address paste is a refresh of that leader’s rows, but dests whose `leader` field does not match the paste (leftover disarmed packs) are dropped; detect poll does the same. Switching back to an earlier Leader re-arms from a fresh backfill, not from revived rows. Candidate lifecycle is `watching_across → armed | disarmed → attempted | expired`; persist source funding/bridge hashes.

## Dashboard knobs (session, persist)

| Knob                    | v1                                                                         |
| ----------------------- | -------------------------------------------------------------------------- |
| Leader                  | address                                                                    |
| Buy size                | ETH, default `0.02`                                                        |
| Slippage                | percent, default `20`                                                      |
| Max snipe tax           | bps, default `700`                                                         |
| Max total entry haircut | bps, default `900`                                                         |
| Boundary guard          | milliseconds, default `25`                                                 |
| Entry deadline          | milliseconds after `T+1s`, default `250`                                   |
| Backfill                | hours, default `6`, clamp `1-24`                                           |
| Exit                    | exactly one of `hold_secs` (default `4`) / `copy_deployer_sell` / `manual` |
| Master                  | `armed` / `paused`; effective state always starts `paused` on process boot |
| Per-row                 | disarm candidate                                                           |

**hold_secs:** start at confirmed successful fill, then sell after `N` seconds. Default 4; replay also evaluates 3.  
**copy_deployer_sell:** after fill, sell when the launch recipient directly calls curve sell or transfers the token. This is post-hoc and may land after a coordinated dump; default remains `hold_secs`.  
**manual:** no auto sell.

Pause gates new entries only; exits and Dump continue. Send ERC-20 approval for the predicted curve immediately after entry broadcast on the next nonce. Curve sell is primary. If the curve is `readyToGraduate` / graduated, exit through the Pons V4 pool using copied, independently implemented PoolKey/swap logic; do not import or call `pons-grad`. Dump must not become unavailable at graduation. Modes do not combine.

v1 has at most one `pending_entry` or open position. Additional matching launches tape `skipped:position_open`.

No TP/trailing in v1.

## Dashboard page

Single page, auto-refresh or SSE:

- Leader + knobs + master toggle
- Feed health: relay up/down, clock offset, last sequence age, fallback status, last fire `detect_source`
- Candidates table: addr, leader, arm ETH, Across time, lifecycle, armed, last event
- Tape: launch time, sleeper, token, explicit allowlist count/addresses, target boundary, predicted tax/fees, block, our buy hash, fill/fail, exit, `detect_source`
- Open position + Dump

Bind localhost and require a random control token plus strict Host/Origin checks for all mutation routes. Operator uses SSM port-forward. Disable public OpenAPI/Redoc in production.

## Execution wallet

Dedicated key: `SLEEPER_PRIVATE_KEY` in the sleeper-only env (or `/var/lib/sleeper/key` mode 0600). Do not reuse or expose Instant/sniper keys to this process. Native ETH on Robinhood must already sit on that EOA (no auto-bridge in v1). Dashboard shows RH ETH balance. If balance `< buy_size + entry gas + approval gas + exit gas reserve`, fire skips and tapes `skipped:no_funds`.

## Telegram

On **fire send** and **fire fail**, ping `TELEGRAM_CHAT_ID` (Robinhood Signals). Candidate-pack summary once per spray (not per dest). A separate sleeper health timer alerts `TELEGRAM_HEALTH_CHAT_ID` on process down, sequence stall, or excessive clock offset with dedup. Do not reuse or re-enable the Radar health timer.

## State

`/var/lib/sleeper/state.json` — leader, last requested master state, knobs, candidate lifecycle, attempted launch hashes, pending entry, tape (cap 200), and zero-or-one open position. One state-owner task serializes all mutations; other tasks submit commands and read immutable snapshots. Atomic fsync + replace prevents torn files. Hot path enqueues persistence work rather than rewriting the file inline.

Effective master always boots `paused`, even if the last requested state was armed. On boot, reconcile pending nonce/hash, never re-buy an attempted launch, and resume the snapshotted exit rule. Persist absolute hold deadline and entry/exit transaction hashes.

## Speed budget

- Launch feed → decode/CREATE2/local quote/prebuild: p95 <25ms.
- Scheduled send begins at `T+1s+boundary_guard_ms`; p95 local scheduling error <20ms after host clock synchronization. Auto-pause if measured clock offset exceeds 20ms.
- No RPC is required on the scheduled send path while the feed/model is trusted. Model uncertainty fails closed.
- Warm detect may lag minutes; that is fine (sleepers sit ~1h).
- Relay WS drop: relay reconnects; sleeper stays on localhost. Do not fall back to explorer for fire.
- Sustained relay silence → RPC fallback (slower), then back to feed.

## Tests (must exist before claiming fire works)

- Band edges at 0.065 / 0.070, below-floor 0.064 rejection, and continued 0.283 / 0.291 / LiFi classification.
- `launchAndBuy` selector + armed `from` → pending launch; same sleeper ordinary buy → no fire.
- Non-ETH `pairToken` → no fire.
- Paused → no send.
- Config-id/economics mismatch and poison CREATE2 address → fail-close.
- TROBI fixture: decode seven exemptions; all seven N+1 buys update reserves; our wallet is not exempt; do not wait for participation.
- FlockFall fixture: empty list; same-second 99% output violates minOut; `T+1` computes 618 bps and becomes eligible.
- Exact curve buy/sell quote arithmetic, fee rounding, clamp, and rate-based minOut match receipt events.
- Boundary scheduler sends once inside the allowed window and tapes `skipped:late` after it.
- Hot scheduled send does not call `getBlock` / `getReceipt` / `getLaunchedToken`.
- Feed fixture retains sequence, block, timestamp, ordered signed tx fields, and survives duplicate/reconnect input without a second attempt.
- Ambiguous send rebroadcasts identical raw bytes; feed/RPC overlap and restart cannot double-buy.
- Approval, 3s/4s hold, manual Dump, curve exit, graduated V4 fallback, and boot recovery.
- Fresh boot is paused; pause blocks entries but not exits.

Use two fixtures: live `launchAndBuy` input + explicit `from` + golden token/curve, and a sanitized synthetic signed transaction inside a Nitro envelope. Input hex alone cannot test signer/hash recovery.

## Acceptance before live

1. Historical replay reports bundle/open cohorts separately, entry fill rate at 700 and 50 bps tax ceilings, median/P10/worst net return, and 3s vs 4s exits after every fee.
2. Shadow mode observes live launches and produces the same predicted tax/output as receipts without signing.
3. On a clock-synced box, boundary scheduling p95 error is <20ms and an intentionally early same-second transaction fails minOut in a fork.
4. One launch produces at most one attempted raw transaction across feed, fallback, reconnect, and restart.
5. Dump succeeds both before and after graduation.

## Deploy

Branch off `origin/main` only. File-checkout onto the box.

- `sleeper-feed.service` Type=simple Restart=always with pinned Nitro artifact and resource limits.
- `sleeper.service` Type=simple Restart=always, Wants/After feed, non-root user, `NoNewPrivileges`, `PrivateTmp`, `ProtectSystem=strict`, and `ReadWritePaths=/var/lib/sleeper`.
- `sleeper-healthcheck.service` + timer are separate from Radar health.
- Confirm killed crates still Exited, `radar.service` inactive, hive-lead still active if it was, relay listening on `127.0.0.1:9642` only, process booted paused, clock offset within budget, and no unrelated Docker status changed.
