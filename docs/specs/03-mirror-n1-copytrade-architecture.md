# Mirror — N+1 multi-venue copytrade

**Date:** 2026-08-30
**Act:** III (26–30 August 2026). This is the architecture that shipped that week in `use2-az2` on the raw Nitro broadcast.
**Status:** Live in that window. Detect p50 on the Ohio box is **351 µs** ([spec 07](./07-nitro-direct-frame-assembly.md)). Fills land at N+1 ([spec 05](./05-ohio-colocation-n1-latency.md), [spec 07](./07-nitro-direct-frame-assembly.md)). The fire EOA is delegated with EIP-7702 ([spec 08](./08-eip7702-eoa-delegation.md)). An earlier in-process gate on the 2-core box, p99 ≤ 25 ms to signed bytes and ≤ 60 ms including sequencer send, was the pre-placement budget; the claimed-recover path and the `use2-az2` move superseded it. Phase 1 decoders (GMGN, Pons, `0xe492912F…ce2B`) are in the tree. **Funding-asset decision (§7.3):** funds in `{native/WETH, USDG}` and encode gates on the funding asset, not the live leg's quote asset. **WETH/native bridge (§7.2):** `MirrorSwapper` wraps and unwraps at `{WETH, address(0)}` hop boundaries so those 194 routes encode. **Constant-product hop (§7.2):** `commandType` 0 is an executed hop kind (on-chain `getReserves`, no fire-path RPC), taking this leader from 91.4% to **98.4%**. `RadarSwapperV4.sol` is not edited. `commandType` 12 / 20 / 3 (1.6%) and clone-curves (`4`) stay out of the fire set. Measured on 2,782 decoded routes of one leader.
**Desk:** Standalone Rust crate `mirror/`, unit `mirror.service`. Second consumer of the Nitro feed. Does **not** modify `sleeper/`, `hive-lead`, or any killed crate.
**Chain:** Robinhood `4663` only.
**Prior:** Act II sleeper desk ([spec 02](./02-pons-sleeper-copy-desk.md): relay, hot-path discipline, fill reconcile) · Act II Instant desk (N+1 floor, receipt-wait) · Act I feed-calldata copy in `core` (+7–11 blocks) · V4 executor (direct to `PoolManager`) · V4 route survey (51 leader routes, every one a linear chain)

**Reusable prior art:** `core/src/copytrade/feed_decode.rs` (GMGN router ABI **only** — that decoder takes the first hop and native pairs; a SAFEMOON-shaped `WETH → SPY → token` route returns `None`. Copy the `sol!` struct, not the `try_decode_swap` policy.) · `validation/src/RadarSwapperV4.sol` + its fork tests (linear `Hop[]` execution, mixed V4→V3 proven; V3 and V4 hops only, funds live in the contract, `onlyOwner`) · `sleeper/pons.py` (curve CREATE2 derivation) · `sleeper/feed.py` (Nitro envelope walk, including silent drop of kind 6). Read as reference; nothing is imported (decision 10).

Never log RPC URLs, private keys, Blockscout Pro keys, or Alchemy keys.

---

## 1. Goal

Copy a small roster of leader wallets into **block N+1** of their trade, across every launchpad and pool venue on Robinhood, using three wallets so trades never queue behind each other, and exit each position on a pure timer of a few seconds.

N+1 is the product. At N+2 or worse the leader's price impact has already been paid and the edge is gone. Every design decision below is subordinate to that.

---

## 2. Development phases

**Each phase is one implementation plan.** A phase does not begin until the previous phase's exit gate is met and the operator says go. Phases are ordered so that live money only enters once a working exit exists — the sleeper incident (a LIVE buy that landed with no exit wired, blocking the desk indefinitely) is the exact failure this ordering prevents.

### Phase 0 — Measurement spike

**Builds:** Feed reader against the live relay, Nitro envelope walk, parallel sender recovery, a throwaway signer, a benchmark harness, and a probe for the round trip from the box to the sequencer. No state, no venue adapters, no trading, no dashboard. Throwaway code is acceptable here; only the numbers are the deliverable.

**Implements:** §6.2 hot path budget.

**Exit gate (the pre-placement budget on the 2-core box):** live steady-state p99 frame-arrival to signed-bytes **≤ 25ms** (connect backlog skipped), and that same in-process p99 **plus sequencer-send p99 ≤ 60ms**. Both numbers are a share of the ~100ms L2 block, with 40% kept as margin for decode and encode. The 200-transaction synthetic remains a fat-block characterization, not the pass/fail. If the round trip dominates, the answer is box placement, not code. That placement is what shipped: [spec 07](./07-nitro-direct-frame-assembly.md) records detect p50 **351 µs** on the `use2-az2` box, which clears this gate.

The original wording was p99 ≤ 10ms on a 200-tx block. That 10ms assumed ~4ms of parallel recover across 8 cores. The box is a 2-core `t4g.small`. Measured: ~165µs CPU per recovery, ~14 tx per live block, live steady p99 4.5ms, sequencer send p99 39.6ms.

### Phase 1 — Detection

**Builds:** Thread topology, roster management, the `Venue` trait with two proving adapters plus the Phase 1 addendum decoder for `0xe492912F…ce2B`, the warm index, classification, decode tiers, persistent state, and the tape. **Decodes and tapes only — no `encode_buy` / `encode_sell` bodies, no signing, no sending.** Trait methods for encode exist as signatures so the interface is complete; they are unimplemented until Phase 2.

The two proving adapters are chosen to exercise both halves of the trait: **the GMGN route source**, which returns a multi-hop `Route` read straight from calldata (every observed `commandType`, including ones we cannot yet execute), and **the Pons V2 curve**, which returns a `Direct` call against an address we derive ourselves. Between them every later adapter is a variation on one or the other. The e492 decoder is a second GMGN-ABI `to`, not a third trait axis. Encode for it is in Phase 2 under the funding-asset gate.

**Implements:** §6.1, §7.1–7.8 decode / classify / index / tiers (not encode), §10.

**Exit gate:** Replay over recorded blocks shows correct venue classification and route derivation; the round-trip cost of live routes is measured and reported (risk 7, the census half); **the share of leader flow per route source and per `commandType` is measured**, which is what sets Phase 4's ordering; the tape distinguishes hops we could execute in Phase 2 (`commandType` 1, 2, 27) from hops we can only decode; and a shadow session on the box tapes would-fire decisions that stand up to manual inspection.

### Phase 2 — Execution

**Builds:** Wallet pool, per-wallet nonce discipline and rollback, per-leader sizing, `minOut` derivation, `encode_buy` / `encode_sell` for the two proving adapters **and for e492 under the funding-asset gate below**, transaction signing, the dual-path send plumbing, and `entry_delta` measurement. **Still shadow: it signs, and does not broadcast.**

Three contract questions are settled here, before any signing is trusted (§7.2, §9):

1. Whether the deployed `RadarSwapperV4` instance is current and sound.
2. **Custody.** The contract as written spends a float it already holds (`execute` is `onlyOwner`, no pull from `msg.sender`). Reusing it means pre-fund, `value = 0` on `execute`, and one instance per wallet so positions do not co-mingle. A swapper that pulls from `msg.sender` and settles to `msg.sender` is a new deployment. Pick one; do not mix. **"Do not mix" is about the mechanism, not the number of balances** — a pre-funded swapper holding both a native/WETH and a USDG float is one mechanism with two balances, which the contract already supports without modification (§7.3).
3. **Wrap.** Skipping GMGN skips its ETH→WETH wrap. The SAFEMOON hop-0 is WETH→SPY, not native→SPY. Phase 2 holds a **WETH float** for hop-0. Separately, 12.2% of this leader's ct-1/2 buys are `USDG → WETH` then `native → meme` — a WETH9 unwrap between hops. Phase 2 puts that bridge **inside the swapper** (§7.2). Do not rewrite V4 PoolKeys to WETH. `Hop` itself **does** change (`uint8 kind`) so constant-product can sit next to V3/V4; that is independent of wrap. The x17z and CP fork tests are the proof, next to SAFEMOON.

**Encode gate:** a decoded route is encodable in Phase 2 when (1) its **hop-0 `token_in` is a funding asset we hold** — `{address(0), WETH, USDG}`; (2) **every hop is `commandType` 0, 1, 2, or Pons `Direct` (27)**; (3) **the hop path is contiguous or WETH/native-bridged** — `token_out[i] == token_in[i+1]`, or the only disagreement is `{WETH, address(0)}`. There is no restriction on the live leg's quote asset: routes replay verbatim, hop for hop. The swapper, not the encoder, performs wrap/unwrap (§7.2). Any other discontinuity is `BrokenPath` and is skipped. `commandType` 12, 20, 3, 4 remain skip.

Pons `commandType` 27 inside a `Route::Uniswap` hop list is also not encodable: the swapper cannot arbitrary-call a curve. Pons execution is `Route::Direct` from `PonsVenue` only. Mixed 0/1/2+27 on a route source is skip until Phase 4.

`commandType` 4 (EIP-1167 clone curve) and the unenumerated tail (`12`, `20`, `3`) are decoded in Phase 1 and **not executed here**. `MirrorSwapper` runs V2 constant-product, V3, and V4 hops plus a WETH/native bridge. Clone-curve hop kinds stay Phase 4. Phase 2 goldens and fork tests use `commandType` 0, 1, 2 plus Pons `Direct` (27).

**Implements:** §6.3, §7.2 encode / wrap / custody, §7.3 funding assets, §7.7, §8, §11 latency panel.

**Exit gate:** Signed bytes match golden fixtures for both proving adapters **plus three e492 fixtures — one WETH-funded contiguous `1`/`2` route, one USDG wrap-bridge route (`e492_x17z.bin`), and one USDG route whose live hop is constant-product (`e492_cp.bin`, from `0x4e74903a…4b7a`)** — a fork test executes SAFEMOON (WETH float), x17z (unwrap), **and** a V3→CP chain at a strictly better fill than the leader's aggregator path, and nonce rollback is proven under every abort path. The two proving adapters remain the gate for the *trait*; the e492 fixtures gate funding-asset, wrap, and CP. `e492_elon.bin` / `e492_pair.bin` remain contiguous USDG goldens.

### Phase 3 — Lifecycle

Horizon-price reconstruction stayed backlog. It did not block this week. Phase 3 lands N+1: commit, DualPath from `live.rs` / `mirror-detect` rather than `fire.rs`, in-flight `Position`, `entry_delta`. Size-up stays fail-closed when `entry_delta` is +2 or worse. The graded book for the week is N+1 ([spec 07](./07-nitro-direct-frame-assembly.md)). The repo still boots paused and shadow-only; that is the public default, not the outcome of the August window.

**Builds (land slice first):** commit nonce on the live path, DualPath from `live.rs` / `mirror-detect` (not `fire.rs`), in-flight `Position`, `entry_delta` when our hash crosses the feed.

**Later slices:** Fill reconciliation, approve-at-fill, sell pre-signing, the exit ticker, position close, restart persistence, dashboard.

**Implements:** §9, §10 restart.

**Exit gate:** **First live money.** One wallet, one leader, minimum size. One clean round trip — buy lands, timer fires, sell broadcasts, wallet returns to free — with `entry_delta` observed at +1. **If that first live round-trip lands at +2 or worse, stop. Do not size up. Reopen Phase 0 (budget) and Phase 2 (send path) before another live send.** One +2 is a failed gate, not a sample of one.

### Phase 4 — Coverage

**Builds:** The remaining coverage, one adapter per task, each with golden fixtures from a real transaction. Three kinds of work: filling in the still-unenumerated `commandType`s (`12`, `20`, `3`, …), which is cheap once a sample exists; **extending the swapper with a hop kind for clone-proxy curves (`4`)**, without which mixed routes that include those hops cannot execute as a linear `Hop[]`; and writing adapters for venues leaders reach directly without a route source, which is not. Constant-product (`0`) moved to Phase 2. Any additional route source found in leader flow is added here too, and is worth more than several venue adapters.

**Implements:** §7, ordered by the venue census mined from the roster's own history rather than by a supplied list.

**Exit gate:** Decode coverage measured on replay against the roster's full observed flow, with the miss log showing what remains and what share of notional it represents. Execution coverage is reported separately: hops we can decode but not yet swap are not counted as closed.

### Phase 5 — Full desk

**Builds:** Three wallets concurrent, full roster, per-leader P&L, the miss log interface, and alerting.

**Implements:** §8 concurrency, §11.

**Exit gate:** None — this is the steady state.

---

## 3. Why the existing copytrade paths lose

Audited before design. Every one of them puts a network round trip between "leader trade observed" and "our transaction broadcast":

| Path | Blocking step | Cost |
|------|---------------|------|
| `core/copytrade` | Waits for the leader's **receipt** before classifying; ~300ms V4 sim after that | +7 to +11 blocks live; Alchemy Transfer logs beat the feed on dedup 13-to-2 |
| `pump` | `resolve_pool` → `getPool` RPC before it can build the swap | one round trip inside the window |
| `pons-grad` | polls `slot0` for up to **2500ms** before firing | multiple blocks |
| `desk` | `run_event_worker` **awaits** `handle_launch` including our own buy receipt | serializes every later trade |
| `sniper` | `resolve_instant_launch` on receipt; `eth_getLogs` fallback every 2s | receipt latency |
| all of the above | `eth_estimateGas` via Alloy's default send path | one round trip |

None of them pre-sign. None of them measure `entry_delta`. The failures are architectural, not linguistic — which is why this design is defined primarily by what is *forbidden* on the fire path.

## 4. Operator decisions (locked)

1. **N+1 or the edge dies.** No fallback that fires later.
2. **Roster is small and hand-pasted:** 3–10 leader wallets, changed per session, dashboard-driven.
3. **Three wallets for concurrency:** one wallet per trade, independent nonces, three concurrent positions.
4. **Pure timer exit.** No leader-sell mirror, no TP/SL, no ladder.
5. **We copy buys only.** A leader selling is not an entry signal and does not shorten a hold — it is decoded for the tape and otherwise ignored. This follows from decision 4 and is stated separately because it is the most likely thing to be silently assumed the other way.
6. **Typical hold is seconds**, per-leader configurable. The 2–10s working range was an assumption and the first real measurement sits above it: one active leader's own median hold is 24 seconds, with only 22% of positions closed inside 10s. The hold is not required to match the leader's, but the range must be configurable well past 10s and calibrated per leader from observed behaviour rather than fixed by taste.
7. **Fixed size per leader**, set on the dashboard. Not proportional to the leader's size. Amended 2026-08-30: the size is a `(size, size_asset)` pair, because leaders do not all fund in native (§7.3, §8). Still fixed, still not proportional.
8. **All venues matter.** Coverage over shipping early. A missed venue is a missed trade.
9. **Decode is best effort**, tiered, never brittle. A partial decode that can pin a token still fires.
10. **Rust, standalone crate, clean room.** No dependency on `core`, `desk`, `sniper`, or `pump`. Reusing a *deployed contract address* is not a code dependency and is allowed (§7.2).
11. **Decode aggregators, execute direct.** A leader's front-end router is a route oracle, never our execution path. We do not pay a competitor's 100 bps to copy their customer (§7.1).
12. **Quote assets are whatever the launchpad chose.** ETH-quoted pools are a special case, not the rule. Nothing may assume a native pair (§7.3).

## 5. Chain facts that constrain the design

| Fact | Consequence |
|------|-------------|
| ~**100ms** L2 block time (Arbitrum Orbit) | Whole budget is ~100ms; a 26ms serial recovery is 26% of it |
| **No public mempool.** Transactions go straight to a private sequencer | We can never see a pending trade. Same-block copy is impossible |
| Feed publishes at **sequencing time**, before execution and before any receipt | We see it ~hundreds of ms before RPC would, but ordering for block N is already fixed |
| **First-come-first-served, no priority auction, no Timeboost** | Gas price buys nothing. Arrival time is the only lever. Priority fee stays 0 |
| Feed carries **signed transactions, not receipts or logs** | We never see events. Pools must be derived from calldata, never discovered from logs |
| Launchpads are **hooks on the one V4 `PoolManager`**, not separate AMMs. long.xyz is hook `0x4e3468…a544`, dynamic-fee | A "new venue" is usually a new hook address on a pool shape we already execute |
| **Tokenized equities are quote assets.** long.xyz quotes in SPY | Routes are multi-hop by default. Single-hop native pairs are the exception |
| Most leader flow arrives through **third-party routers** that spell the whole route out in calldata | Route discovery is free for that flow, and the router's fee is ours to avoid |

**N+1 is therefore a hard floor, not a tuning parameter**, and the race is entirely about how fast a frame becomes bytes on the sequencer's socket — against other bots reading the same frame at the same instant.

## 6. Architecture

### 6.1 Process and threads

New crate `mirror/`. Own systemd unit. Connects to the existing relay at `ws://127.0.0.1:9642/feed` as a second consumer; no new ingestion infrastructure.

| Thread | Responsibility | May block? |
|--------|----------------|------------|
| **Feed reader** | Owns the socket. Walks the Nitro envelope (batch kind 3, signed kind 4, brotli kind 9) down to raw signed-tx payloads. Kind 6 is ignored — not a signed-tx payload; sleeper drops it the same way. Nothing else. | Never |
| **Fire path** | Recover senders, match roster, classify, derive target, quote, claim wallet+nonce, sign, write. One synchronous pass. | Never |
| **Reconciler** | Receipts → fills; nonce rollback; wallet resync; index backfill | Yes |
| **Exit ticker** | Min-heap of pre-signed sells keyed by deadline; sleeps until the next one | Yes (on its own timer) |
| **Dashboard** | Axum on `127.0.0.1:8789`, token-guarded. Reaches the engine only via the command queue | Yes |

The feed reader is the thread Nitro kills on a write timeout. That is what took sleeper to 125s of sequence age, so it does no work beyond framing.

### 6.2 Hot path and budget

On each frame, in order:

1. Walk the envelope to raw signed-tx payloads (feed reader).
2. **Recover senders in parallel** across cores. This is the dominant in-process cost. Speculative: ~0.128ms per transaction with a native secp256k1 backend, so a 200-transaction block is ~26ms serial and ~4ms across 8 cores. **Measured on the box (2 cores):** ~165µs per recovery; a 200-tx synthetic is ~22ms p99; live blocks carry ~14 tx and recover in 4.5ms p99 once connect backlog is triaged off the path.
3. Match `from` against the roster (3–10 addresses, hash set).
4. Classify `to` against the route sources, the static registry, and the warm index (§7.5).
5. Decode the leader's trade into a route — read from calldata for a route source, derived by arithmetic otherwise (§7.2, §7.6).
6. Compute size (per-leader constant) and `minOut` (§7.7).
7. Claim a free wallet and its locally-tracked nonce (§8).
8. Encode, sign, write.

**Target: in-process p99 ≤ 25ms** on live steady-state, and **that p99 plus sequencer-send p99 ≤ 60ms**. Both are Phase 0's gate, derived from the ~100ms block rather than from an 8-core assumption. A `to`-prefilter is still deferred: it can silently skip a leader at an unindexed venue, and the measured budget does not need it.

The feed reader **must triage** relay connect backlog: keep only the newest frame of a multi-frame replay message, and skip any message already later than one block. Unfiltered, that backlog head-of-line blocked live copies for ~700ms. Warm the rayon pool and secp256k1 context at boot so the first live frames are not the cold-start 12ms.

**Forbidden on this path, without exception:** any RPC call, any receipt fetch, any `estimateGas`, any pool lookup, any balance or nonce query, any simulation, any disk fsync, any lock held across a syscall. Enforced structurally — the fire path is given no client, no provider, and no runtime handle, so it *cannot* perform I/O. That is stronger than sleeper's string-grep guard test.

### 6.3 Send

Write to an **already-established** connection. Do **not** await the response on the fire path — the transaction hash and any error are handed to the reconciler.

Send the **identical raw bytes to the exec RPC and the sequencer simultaneously**. Same signed transaction, same hash, so Nitro deduplicates and there is no double-spend risk; we take whichever path is faster on the day. Sleeper's handoff records the sequencer HTTP endpoint rate-limiting and dropping, which argues against depending on it alone, not against using it as one of two.

## 7. Routes and venue adapters

### 7.1 Two classes of address

A leader's `to` falls into one of two classes, and conflating them is what broke the previous attempts.

**Route sources** are the front-ends leaders trade through — GMGN's router `0x65050a9b…40dc` and whatever equivalents other leaders use. They do not hold the market. They describe a route and charge for describing it.

**Execution targets** are where the market actually is: the Uniswap V4 singleton `PoolManager` `0x8366a3…0951`, individual V3 pools, Pons curves, Instant.

**We decode route sources. We never call them.** GMGN charges **100 bps on entry and 100 bps on exit**, both in ETH, both to the same collector `0xb8159ba3`. On a buy it is skimmed off the input before wrapping — a 0.075 ETH buy wrapped exactly 0.07425 WETH. On a sell it is skimmed off the proceeds after unwrapping, which produces **no log at all** and is visible only in the call trace: two sampled sells paid 1.0000% of output to that same address. Anyone auditing fees from receipts alone would see the entry fee and conclude there was no exit fee.

That 200 bps round trip is a paid product's subscription, not a cost of trading, and against a hold measured in seconds it is plausibly larger than the entire edge. The V4 executor design reached this independently and sized the entry half identically: executing directly against `PoolManager` "avoids the aggregator router fee leaders pay, worth roughly 100 bps of entry advantage, which is far larger than tens of milliseconds of delay."

**What we do not avoid** is the venue's own fee, which sits underneath and which we pay exactly as the leader does — roughly 100 bps skimmed in the intermediate asset on one sampled curve, and more on the dynamic-fee hook. Cutting the route source out recovers 200 bps of a larger number; it does not make the round trip free, and risk 7 stands.

The second reason is control. Their router is a competitor's contract; it can change ABI, raise its fee, allowlist callers, or pause, and none of that would be our decision.

### 7.2 The leader's route is a free oracle

Decoding a route source is nonetheless the single highest-value thing this bot does, because **the complete route is already in the calldata**. No factory call, no `getPool`, no receipt, no log. This is what makes the no-I/O fire path achievable across venues we have never seen.

GMGN's ABI is already in the repo at `core/src/copytrade/feed_decode.rs`:

```
swap(SwapCommand[] commands, address recipient, uint256 amountIn,
     uint256 amountOutMin, uint256 deadline)

SwapCommand = (uint8 commandType, address currency0, address currency1,
               address payer, uint24 fee, int24 tickSpacing,
               address hooks, bytes hookData, address poolManager, bytes32 salt)
```

Worked example — the long.xyz SAFEMOON buy, `0x022519d4…43b2`, decoded and confirmed against its receipt:

```
recipient 0x0 (router pays msg.sender)   amountIn 0.075 ETH
hop 0  commandType=1  WETH → SPY       payer=0xddcbba…ab5e  fee 500       tickSpacing 10
hop 1  commandType=2  SPY  → SAFEMOON  poolManager=0x8366a3  fee 0x800000  tickSpacing 8
                                        hooks=0x4e3468…a544
```

`commandType` is a venue enum, and `payer` is a misnomer inherited from the earlier decoder — it holds the venue-specific target address. Confirmed by decoding real buys and probing each target:

| `commandType` | Venue | Target in `payer` |
|---|---|---|
| 0 | Constant-product pool (answers `getReserves()`) | pool address |
| 1 | Uniswap V3 (answers `slot0()`) | pool address |
| 2 | Uniswap V4 | none — `poolManager` + PoolKey |
| 4 | Bonding curve behind an **EIP-1167 minimal proxy** (45-byte target) | clone address |
| 27 | Pons bonding curve | curve address |

The gaps are unenumerated, not absent. Each new value costs one match arm once a sample transaction exists, which is the cheap half of Phase 4. Decoding ten days of one active leader — 1,800 swaps, all of which parsed — gives the real distribution: `1` and `27` and `2` account for about 85% of hops, with `26` a distant fourth and `0`, `5`, `6`, `8`, `12`, `28` in the tail. Three match arms buy most of the coverage; the tail can arrive over time without blocking anything. Route length in that sample was 65% single-hop, 28% three-hop, 7% two-hop.

**Fields are populated even where they are meaningless.** The `commandType = 0` hop carried `fee = 3000` and `tickSpacing = 60` while its target answers `getReserves()` and has no such parameters. An adapter must read only the fields its command type defines and ignore the rest; treating a populated field as a meaningful one is how a constant-product pool gets mistaken for a V3 pool.

**`currency0`/`currency1` are directional, not sorted — resolved.** The field names imply Uniswap sort order, and three of the sampled hops were consistent with either reading. A `VIRTUAL → MOCHA` hop settled it: `currency0` is numerically greater than `currency1` there, which a sorted pair cannot be. They are `tokenIn, tokenOut`. **A V4 adapter must therefore sort the pair itself to build the PoolKey and take `zeroForOne` from the direction** — reading them as a PoolKey directly produces a wrong key roughly half the time. Our `Hop` is already expressed as `tokenIn`/`tokenOut`, so the translation is direct.

**There is more than one route source, and not all of them are ABI-encoded.** `0x55c20f86…6599` / selector `0x08c1284c` is a second live router, 21.5 KB of code, whose entire route is a single **packed `bytes` blob** — addresses sit at unaligned offsets, and the observed route ran four hops, `WETH → USDG → GLD → cbBTC → BTCCat`, mixing V3, V4, and other pool kinds. `sol!` will not decode it; that adapter is a hand-written parser reverse-engineered from samples, and it should be scoped as its own task rather than folded in with the enum work.

A third live route source, observed 2026-08-30: `to` `0xe492912F37C2A4eCa45D42DC67548F4C6Cd7ce2B`, from `0x2a16E2aAA49774d4446b1B5732872CF932396b00`. Same `swap` selector and `SwapCommand[]` ABI as GMGN (`0x4d819a2a`). Inner hops are V3/V4; `poolManager` in the sampled calldata is `0`. Decode it and never call it. **Phase 1** implements `claims` / `decode` / `observe` for that `to`. Encode is Phase 2 under the funding-asset gate. A new proxy with the same ABI is a miss until its address is listed; packed `0x55c20f86…6599` stays Phase 4.

| Token path (explorer) | Tx |
|---|---|
| USDG / WETH → x17z (V4 + Pons MemeHook) | [`0x5abdf244…3760`](https://rh-scan.com/tx/0x5abdf244f4907432b9a0453c61e765d2a702172abc3b53eff7b79e9c086c3760) |
| USDG / TSLA → ELON (V4) | [`0x0e5605e0…5a27`](https://rh-scan.com/tx/0x0e5605e006fc3fc35291872e03357443929df2e607432ab03d9d7a564e4b5a27) |
| USDG / SPY → PAIR (V4) | [`0x94933bff…a1eb`](https://rh-scan.com/tx/0x94933bff6bbf9f5d5e4edfaa20d2eb5d8361deec5bbec4fe1f9ab768204da1eb) |

The translation to execution is still `execute(Hop[] hops, uint256 amountIn, uint256 minOut)`. `RadarSwapperV4` used a bool `isV4`; Phase 2's `MirrorSwapper` uses `uint8 kind` so constant-product can sit next to V3/V4:

| GMGN `commandType` | Our `Hop` / `Route` | When we execute it |
|---|---|---|
| 1 (V3) | `Uniswap`: `kind=1`, `pool=payer`, fee and tickSpacing copied | Phase 2 |
| 2 (V4) | `Uniswap`: `kind=2`, `hooks` copied, `pool=0` | Phase 2 |
| 0 (constant-product) | `Uniswap`: `kind=0`, `pool=payer`; fee/tickSpacing **ignored** | Phase 2 |
| 27 (Pons curve) | `Direct` call to the curve at `payer` | Phase 2 |
| 4 (EIP-1167 clone curve) | decode now, swapper hop kind in Phase 4 | Phase 4 |
| 12, 20, 3, … | decode now, skip encode until identified | Phase 4 |

A mixed route that contains a `4` or unenumerated hop cannot be split into `Direct` + `Uniswap` without a composer. Linear `Hop[]` is the execution model.

`MirrorSwapper.Hop` is **not** ABI-identical to `RadarSwapperV4.Hop`. The bool `isV4` cannot name three venues. Phase 2 uses:

```
Hop = (uint8 kind, address tokenIn, address tokenOut, uint24 fee, int24 tickSpacing, address hooks, address pool)
kind 0 = CP, 1 = V3, 2 = V4
```

`execute(Hop[], amountIn, minOut)` keeps that shape. Do not call a deployed `RadarSwapperV4`; deploy `MirrorSwapper`.

Two facts make linear replay sufficient. The V4 route survey found **no split routes at all** across 51 observed leader paths — every one is a linear chain — and `RadarSwapperV4.t.sol` already proves a mixed V4-then-V3 chain on a fork.

**The deployed `RadarSwapperV4` is not a drop-in funding model.** `execute` is `onlyOwner`, spends ETH/tokens already sitting on the contract, and never pulls from the caller. Reusing the address is allowed (decision 10); reusing the *custody posture* is a Phase 2 choice, not an assumption. Three wallets on one shared instance co-mingle the float. Per-wallet instances, or a new swapper that pulls from `msg.sender` and settles to `msg.sender`, are the two clean options.

**Skipping the router skips the wrap — two different problems.** GMGN wraps native to WETH (and skims 100 bps off that wrap) before the first hop. Hop-0 of WETH→SPY against a native float will fail; Phase 2 holds a WETH float and the SAFEMOON fork test is the proof.

The second problem is **mid-route**, not hop-0. On this chain V4 native is `address(0)` and WETH is a different ERC-20. Leader routers unwrap between `USDG → WETH` (V3) and `native → meme` (V4). Measured on the e492 leader: **194 of 1,590** ct-1/2 buys (12.2%), all USDG-funded. That is not a new venue and not a PoolKey rewrite — rewriting hop-1 to take WETH would hash the wrong V4 pool.

**Phase 2 puts the WETH/native bridge in the swapper, not in the encoder.** Before the `BrokenPath` check, if the only mismatch is `{WETH, address(0)}`, materialize any V4 credit (`take`, same as the V4→V3 boundary) then `WETH.withdraw` or `WETH.deposit{value:}`. Any other mismatch still reverts `BrokenPath`. Encoder sends the leader hops verbatim.

**Phase 2 also runs constant-product hops.** `commandType` 0 is a V2-style pair at `payer`. On this e492 leader every such hop has `fee = 0` in calldata (the field is meaningless, §7.2 above) and never uses native. `MirrorSwapper` therefore: `take` if a V4 credit is in flight, `transfer` `tokenIn` to the pair, `getReserves()` **on-chain** (not a fire-path RPC), `getAmountOut` with **30 bps** (Uniswap V2 default; file-copy the math from `RadarSwapperV2.sol`), `pair.swap`. Do not pass `hop.fee` in as `feeBps` — on this leader it is 0, and on GMGN samples it has been a V3-looking `3000`. Direction from `pair.token0()` vs `hop.tokenIn`. A fork test against a real ct-0 live hop fails closed if 30 bps is the wrong fee for that pair.

Measured: adding ct 0 takes this leader from **1,590 / 1,740 = 91.4%** to **1,712 / 1,740 = 98.4%** (+122 buys, all of whose live hop is ct 0). The remaining 28 buys (1.6%) carry `commandType` 12, 20, or 3 and stay Phase 4.

The change lives in a **mirror-owned copy** (`validation/src/MirrorSwapper.sol`), file-copied from `RadarSwapperV4.sol` then extended. Do not edit `RadarSwapperV4.sol`: `core` pins that bytecode in `venues/abi.rs`. Phase 2 deploys `MirrorSwapper` per wallet. WETH is a chain-4663 constant. `Hop.kind` is the ABI break vs `RadarSwapperV4` — required once there are three hop kinds, not because of wrap.

Reusing a *deployed* `RadarSwapperV4` address is an address dependency, not a code dependency, and does not breach decision 10. Phase 2 does not reuse that address. Clone-curve (`4`) hop kinds remain Phase 4.

**Sells use the identical call — confirmed.** Same `to`, same selector, same 10-field command struct. The only differences are that `msg.value` is zero and `amountIn` is denominated in the token being sold. Direction is therefore read as `value == 0`, not from any field. Two sampled sells independently reconfirmed that `currency0`/`currency1` are directional, one of them ending `cbBTC → NATIVE` where `currency1` is `address(0)`.

The MOCHA sell is the MOCHA buy reversed hop for hop, against the same two targets, which is the design's assumption made real. The BTCCat sell is not: that token was **bought through one route source and sold through the other**, over a two-hop path where the buy took four. Leaders do not treat entry and exit as one route, and two paths of very different length exist between the same pair. Our sell should take the shortest path we know back to the entry's funding asset (§7.3, §9), which the warm index can accumulate from observed sells, rather than mechanically reversing a long entry route.

Two smaller facts worth not rediscovering: `deadline = 0` appears on both sells and the router accepts it, and `commandType = 27` curves are not always native-quoted — one sampled curve is quoted in cbBTC.

### 7.3 Quote assets are not always ETH

The SAFEMOON pool is quoted in **SPY — "SPDR S&P 500 ETF Trust • Robinhood Token"**, not ETH. That is not an oddity of one launchpad; it is what a chain with tokenized real-world assets looks like. Four sampled buys were quoted in four different assets — SPY, VIRTUAL, cbBTC, and WETH — and one crossed USDG and GLD on the way. The funding currency is not the quote asset, and a route's leading hops exist purely to convert it — and that funding currency is not always ETH either, as the measurement below shows.

Quote asset is a property of the individual pool, not of the launchpad: the same dynamic-fee hook family appears both SPY-quoted and WETH-quoted. Nothing may infer the pair from the venue.

Three consequences:

- **Fixed sizing survives**, because size is still a fixed per-leader amount independent of the pair — but it is denominated in the leader's **funding asset**, not always in native. See the funding-asset measurement below and §8. How that asset *enters* the swap is the Phase 2 custody/wrap choice: either the wallet's `msg.value` on a pull-from-sender swapper, or a pre-funded float the owner-only `execute` spends with `value = 0`. Decision 7 is unaffected either way. Do not write encode paths that assume `msg.value == size_wei` until custody is picked.
- **The route has a boring leg and a live leg.** WETH→SPY is a deep, slow V3 pool; SPY→token is the volatile one. `minOut` tolerance belongs on the live leg (§7.7).
- **A quote-asset inventory is the real optimization**, not a requirement. Holding SPY lets us drop the V3 leg entirely and hit the meme pool in one hop — less gas, shorter calldata, less slippage. It costs a treasury and equity exposure between trades. Explicitly deferred past Phase 4. **This is inventory in the live leg's quote asset, and is a different thing from holding the leader's funding asset** — see below.

#### Funding asset is the gate, not quote asset — measured

An early Phase 2 proposal was to restrict encode to routes whose **live leg** is native- or WETH-quoted. That is the wrong axis, and the measurement inverts it. Decoding **every** `0xe492912F…ce2B` route of leader `0x2a16E2aA…6b00` — 2,782 routes, all of which parsed, 1,740 of them buys and 1,042 token-funded sells — gives two very different distributions:

| Axis | Distinct assets across buys | Share covered by holding native/WETH |
|---|---|---|
| **Funding** asset (hop-0 `token_in`) | **3** — WETH 52.1%, USDG 36.0%, native 11.9% | 64.0% |
| **Live-leg** quote (final hop `token_in`) | **31** | 67.2% |

The funding axis converges on two balances. The live-leg axis diverges into 31 assets, mostly tokenized equities (NVDA, SPY, MSTR, HOOD, DJT) and memes — an equity book, which is exactly the deferred quote-asset inventory above.

**The live-leg restriction only exists if the funding legs are dropped.** Holding the funding asset and replaying the route verbatim means the intermediate asset is consumed inside a single `execute(Hop[])` and never held, so there is no exposure to restrict. The leader's route is a free oracle (§7.2); shortening it is second-guessing the oracle for no gain.

Coverage of that leader's 1,740 buys under the Phase 2 encode gate:

| Float | Buys encodable | Share |
|---|---|---|
| native/WETH only, ct 1/2 | 980 | 56.3% |
| native/WETH + USDG, ct 1/2 | 1,590 | 91.4% |
| **+ ct 0 constant-product** | **1,712** | **98.4%** |

USDG alone is worth +35.1pp on the ct-1/2 set. Adding constant-product (`0`) is **+122 buys**. The residual **28 buys (1.6%)** are `commandType` 12 / 20 / 3, unidentified, Phase 4.

**A USDG float costs no contract change for the *float*.** `_balanceOf` already branches on `address(0)` versus ERC20, `_payV4` transfers any ERC20 to the `PoolManager` and settles, and the V3 callback pays whatever the pool asks. Payment is `transfer`-then-`settle`, never `transferFrom`, so **no token approval is needed**. The WETH/native *bridge* is a separate, small change in `MirrorSwapper` (§7.2), not a reason to skip USDG-funded native-quoted memes. The operational risk of a float in an issuer-controlled stablecoin (freeze, blocklist) is a treasury concern, not an architectural one.

**Decision: Phase 2 funds in `{native/WETH, USDG}` and gates on the funding asset.** Funding assets are a per-leader roster property (§8), and a new one is a one-line addition gated on a fixture — bounded to assets actually observed as hop-0 `token_in` in roster flow, never speculative.

### 7.4 The trait

The engine knows nothing about any specific launchpad. Adding a venue is one file plus fixtures.

```rust
trait Venue {
    fn id(&self) -> VenueId;

    /// Cheap ownership check: `to` + selector, against the warm index.
    fn claims(&self, to: Address, selector: [u8; 4], idx: &WarmIndex) -> bool;

    /// Decode the leader's trade into a route. Pure. No I/O.
    fn decode(&self, tx: &FeedTx, idx: &WarmIndex) -> Decoded;

    /// Build our buy along the same route. Pure. No I/O.
    /// `size` is denominated in the route's hop-0 `token_in` — the leader's
    /// funding asset (§7.3), not always native. Phase 1 shipped this
    /// parameter as `size_wei`; Phase 2 renames it, since the unit is
    /// per-leader.
    fn encode_buy(&self, t: &LeaderTrade, size: u128, min_out: U256) -> Call;

    /// Build the sell of an exact token amount along the shortest known
    /// path back to the entry's funding asset (warm-index sells, not a
    /// mechanical reverse of entry). Pure. No I/O.
    fn encode_sell(&self, p: &Position, amount: U256, min_out: U256) -> Call;

    /// Learn from any transaction: launches, pool creations, curve deploys.
    fn observe(&self, tx: &FeedTx, idx: &mut WarmIndex);
}
```

`Decoded` is `Exact(LeaderTrade) | Partial(LeaderTrade) | None` (§7.8). `Call` is `{ to, value, calldata }`. Phase 1 implements `id` / `claims` / `decode` / `observe`. Phase 2 implements `encode_buy` / `encode_sell` for the proving adapters. A Phase 1 adapter that panics or `todo!`s on encode is correct; one that ships a guessed `Call` is not.

A `LeaderTrade` carries a `Route`, which is either `Uniswap(Vec<Hop>)` — replayed through our own swapper — or `Direct(Call)` for venues that are not Uniswap hops, such as a Pons curve. Adapters overwhelmingly produce routes; only one piece of code encodes and sends them. That is why a single adapter over a route source covers many launchpads at once, and why the per-venue adapters of Phase 4 are mostly about venues leaders reach *without* a route source.

### 7.5 Classification

Key on **`to` plus selector**, never on selector alone. The repo has already been burned by this: `0x59a87bc1` is the Pons V2 curve `buy`, not Instant, and `0xd04c6983` is the Pons curve `sell`, not an Instant dump — the hive-lead documents conflate them because the same spray wallets do both. `sleeper/detect.py` even carries a `SELECTOR_BUY` constant it never uses.

`to` resolves against three tables:

- **Route sources** — third-party front-end routers: GMGN's `0x65050a9b…40dc` (Phase 1 decoder), `0xe492912F…ce2B` (Phase 1 addendum decoder; §7.2), `0x55c20f86…6599` (no decoder until Phase 4), and any other found in leader flow. Decoded, never called (§7.1).
- **Static registry** — known venue contracts: Pons V2 `LaunchAndBuy` and factory, the Instant `LiquidityLauncher` and `InstantLaunchStrategy`, the V4 `PoolManager`, the universal router, the V3 `SwapRouter02`, the Pons V1 factory.
- **Warm index** — per-token dynamic addresses: Pons curves, V2/V3 pools, V4 pool keys.

Route sources are checked first, because a hit there yields the whole route and makes the other two tables unnecessary for that transaction.

### 7.6 The warm index, and why there are no logs

**The feed carries transactions only.** Every existing sniper finds its pool from an `Initialize` or `PoolCreated` log, which is exactly why they all end up waiting for a receipt. We cannot and will not.

This is workable because these addresses are deterministic:

| Venue | Target derivation |
|-------|-------------------|
| Pons V2 curve | CREATE2 from launch calldata; salt `keccak(abi.encode(originalDeployer, params.salt))` via `PonsV2LaunchDeployer`. Already proven in `sleeper/pons.py` — port it |
| Pons V2 graduated | Uniswap V4 pool key with the meme hook, `fee=0`, `tickSpacing=200` |
| Instant | Uniswap V4 pool key fixed by construction: `currency0=0`, `currency1=token`, `fee=2500`, `tickSpacing=25`, `hooks=0` |
| Pons V1 | Uniswap V3 pool, CREATE2 from the V3 factory, token pair, and `fee=10000` |
| Any V3 pool | CREATE2 from factory, sorted pair, fee tier, init-code hash |
| Any V2 pool | CREATE2 from factory, sorted pair, init-code hash |
| Any V4 pool | No address at all — a pool is `keccak(PoolKey)` on the singleton `PoolManager`. Only the key shape is needed |

The index caches everything derived and grows from `observe` as launches cross the feed. The reconciler may backfill older tokens over RPC **off the hot path**. A cache miss on the fire path is a derivation, not a lookup.

Route-source trades bypass this table entirely — their pool keys and pool addresses arrive spelled out in the calldata. The index still records what it learns from them, so a later leader who trades the same token *without* a route source is already covered.

### 7.7 `minOut` without reserves

We cannot read pool reserves without a network call, so we derive the bound from the leader's own calldata: their `amountIn` and their `amountOutMinimum` give an implied price floor, free of state. Our `minOut` is that implied rate scaled to our size and discounted by a configured slippage.

**Funding in the leader's own asset is what makes this a pure ratio.** `min_out = leader_amount_out_min × our_size ÷ leader_amount_in` is unit-free only when our size is denominated in the same asset as their `amountIn` — which the funding-asset decision (§7.3) guarantees, since we replay hop-0 from the asset they funded. No quote call, no oracle, no cross-asset rate on the fire path. Dropping the funding legs would forfeit this: their floor prices a route we did not take, forcing the absolute-floor fallback below on routes that currently do not need it.

This is a **safety bound, not an optimization** — it exists to stop a catastrophic fill, the way sleeper's `minOut` makes a 99%-snipe-tax buy revert rather than accept. We are always executing after the leader has already moved the price, so the discount must be generous.

Where an adapter can model the venue exactly — the Pons curve, whose integer math already exists — it computes the real quote instead.

On a multi-hop route the implied rate spans the whole path, but the risk does not. Set the tolerance against the **final hop** — the one into the meme token — and treat the funding legs as fixed. A generous whole-path discount would otherwise be dominated by a WETH→SPY leg that barely moves.

**Whether the fallback is the common path depends entirely on the leader.** Two of three arbitrarily sampled GMGN buys carried `amountOutMin = 0`, which yields no implied rate to scale. Yet one active leader set a real floor on all 1,130 of their buys over ten days, and the e492 leader set one on **all 2,782** of their decoded routes without exception (§7.3) — so for that leader the implied rate is the path and the absolute floor is genuinely the exception. This is a per-leader front-end setting, so the implied rate is reliably available for some leaders and never available for others. The other breaking case is a venue we can only partially decode. Both fall back to a configured **absolute floor per venue**, which must therefore be treated as a first-class mechanism with real calibration, not a defensive constant nobody tunes — and the tape should record which basis each fill used.

A leader routing through GMGN pays 100 bps that we do not. Their `amountOutMin` is therefore struck against 99% of their stated input, and deriving our rate from their nominal `amountIn` understates the floor by that much. Small, one-directional, and in our favour — but it must be an explicit constant per route source, not an accident.

### 7.8 Decode tiers

Best effort, never brittle:

| Tier | Meaning | Behaviour |
|------|---------|-----------|
| **Exact** | Known venue, full ABI parse, precise target and a real `minOut` basis | Fire |
| **Partial** | Route not fully parsed, but a token address and an ETH amount are recoverable — an address scan that resolves candidates against the warm index (microseconds) | Fire, on the absolute floor. Switchable **per leader** |
| **Unknown** | No token can be pinned | Skip, and record the raw calldata in the miss log |

The partial-tier scan must be **unaligned**. Word-aligned scanning is the natural implementation and would have worked against every ABI-encoded router, but the second route source packs its route into a `bytes` blob where addresses sit at arbitrary byte offsets. Scanning every 20-byte window costs microseconds and is the difference between partial coverage of that router and none.

Every fill is taped with the tier it fired at, so partial-tier profitability is measurable and tunable.

The **miss log is a feature**: each undecodable leader trade is the specification for the next adapter. That is how coverage grows through Phase 4 without blocking the earlier phases.

## 8. Wallets, nonces, sizing

Three wallets (count configurable), each with its own key and its own **locally tracked** nonce. The fire path never asks the chain for a nonce or a balance; balances come from a warm cache on a background tick. That cache is precisely what `pons-grad` gets wrong by calling `refresh_balances()` inside `execute_buy`.

**Claiming** is the concurrency model: take the first wallet with no open position, no entry in flight, and enough cached balance **of that leader's funding asset**. Since the asset is named in the leader's roster entry, this is a keyed lookup in the warm balance cache, not a search, and stays off the fire path. One open position per wallet. When all three are busy we **tape a skip, we do not queue** — a copy that fires three blocks late is worse than no copy.

**Nonce rollback is mandatory on every abort path.** Sleeper was found on the box with its next nonce at 2 against a chain nonce of 1, which would have left the next live send stranded behind a permanent gap, unmined, looking exactly like a broken send path. Here the same bug silently removes one of three wallets from service. The reconciler additionally watches for a send that never lands and resyncs that wallet from the chain, off the hot path.

**Sizing** is a fixed amount per leader, set on the dashboard, independent of the leader's own size. It is a pair — `(size, size_asset)` — because leaders do not all fund in native: the e492 leader funds 52.1% of buys in WETH, 36.0% in USDG, 11.9% in native (§7.3), and sizes in fixed notional per asset (0.05 / 0.1 / 0.2 / 0.3 ETH, and 100 / 200 / 500 / 1000 USDG). Naming the asset per leader keeps Decision 7 fixed-and-not-proportional while removing any need for a USDG/ETH rate on the fire path. A rate is needed only to aggregate P&L across leaders on the dashboard, which is off the hot path.

**Not every leader buy is a signal.** An active leader's ten-day history is 1,130 buys across 312 tokens, and the median buy is 0.001 ETH. Those dust buys are not probes preceding a real entry — 94% of tokens were already sized on the *first* buy — so they are follow-on noise on positions already open. Copying them would mean firing several times per token at full size on no new information.

Two filters follow, and both are per-leader. A **minimum leader size** below which a buy is taped and ignored; on this leader a threshold anywhere around 0.005 ETH cleanly separates 696 dust buys from 434 real ones. And **first buy per token wins** — later buys on a token we already hold are noise by default.

**Duplicate trades.** Dedup is keyed on the leader's transaction hash, so two genuinely distinct trades both fire if wallets are free, including two different leaders buying the same token in the same block. That is intended, but it compounds our own price impact (risk 4 in §13), so there is a `max_wallets_per_token` knob defaulting to 1. Set it to 3 only deliberately.

**Gas:** priority fee is **0** and stays 0 — the chain is first-come-first-served with no priority auction, so paying more buys nothing. `estimateGas` is never called.

Gas limits are pinned, but **one constant will not do**. The SAFEMOON buy burned 1,007,108 gas across two hops with a stateful hook; a single-hop Pons curve buy is a fraction of that. The limit is a function of hop count and hop kind, with the per-hook worst case measured from real transactions and a deliberate margin on top. Pinning too low reverts the trade; pinning uniformly high is harmless on this chain and is the safe default when a hook is new.

## 9. Fill, hold, exit

**Anchor the hold on local monotonic time at the instant our own entry is seen crossing the feed.** Do not anchor on the block timestamp: timestamps are second-granularity while blocks are 100ms, so roughly ten blocks share one, and a four-second hold would carry up to a second of slop. If we never see our entry, fall back to the broadcast instant plus one block.

A feed sighting means our transaction was **sequenced**, not that it succeeded — a `minOut` revert is a designed-for outcome. The sighting starts the clock; the receipt confirms success and the actual token amount.

On a confirmed fill: broadcast the approve immediately and **pre-sign the sell right away**, so the deadline is a single socket write with nothing left to compute. If the deadline arrives before the receipt, fetch `balanceOf` once and sell that; a zero balance proves it never filled. On a reverted entry, release the wallet, open nothing, tape it.

The timing works because blocks are 100ms and holds are seconds: a 2–10s hold leaves 20 to 100 blocks between our fill and our exit, so the receipt is in hand long before the timer, and pre-signing an exact amount is the normal case rather than the lucky one.

**Approvals are asymmetric and easy to forget.** A native-funded buy needs no ERC-20 allowance, whether it arrives as `msg.value` or as a spend from a swapper float. A sell moves an ERC-20 and does, so every position needs the token approved before its timer expires. The sampled leader sells confirm the shape: tokens are pulled from the EOA by `transferFrom`, against an allowance granted in an earlier transaction and consumed exactly to zero. That approve is a real transaction consuming a real nonce on the same wallet — harmless, because one wallet holds one position and is busy regardless, but it must be modelled in the nonce discipline of §8 rather than discovered at the first exit. If custody is in-swapper, the approve is wallet→swapper (or already implicit in the float). If custody is pull-from-sender, we approve once, unbounded, to our own swapper, so it is one transaction per token rather than one per sell. The leader's exact-to-zero approve is not our model.

**The sell walks a route back to the funding asset the entry spent** — the shortest path the warm index knows, not the entry route reversed (§7.2, `encode_sell`). For a native- or WETH-funded entry that is the original "back to native"; for a USDG-funded entry it is back to USDG, which is symmetric with the entry, shorter than forcing a path to native, and denominates that position's P&L in dollars. The warm index therefore accumulates shortest paths **per funding asset**, not only to native. A position records its entry funding asset so the exit does not have to infer it. If custody sits inside the swapper contract rather than the wallet, three wallets sharing one deployed instance would co-mingle positions; resolving that — per-wallet instances, or a swapper that settles to `msg.sender` — is a Phase 2 prerequisite, not a Phase 3 discovery.

**The exit is not a race.** We are not competing to a specific event, so the exit path may make a network call in a corner case where the entry path never could. What matters is that the timer is exact and that it never silently fails to fire.

## 10. State and restart

Single-writer, crash-safe, persisted. Must carry: per-wallet nonces, open positions with deadlines and pre-signed sells, entries in flight, the roster and its per-leader settings, and the durable dedup set of leader transaction hashes.

Dedup matters more than it appears: when the relay reconnects it **replays its backlog**, so replayed frames must be able to update the warm index while being structurally incapable of firing. Sleeper's catchup / `never_send` flag carries over unchanged.

**On restart we never auto-broadcast.** A position whose hold expired while the process was down becomes manual and waits for the operator.

Boot state is **SHADOW and paused**, as sleeper does.

## 11. Dashboard and measurement

`127.0.0.1:8789`, token-guarded, loopback only. Not public.

The panel that justifies the project: **`entry_delta` — which block we landed in relative to the leader's — measured on every trade and shown on the front page**, next to p50/p99 of frame-to-wire. The desk handoff concedes that `entry_delta=+1` was designed for and never measured live. If it drifts to +2 the edge is gone, and that must be visible in minutes.

Also: the roster with per-leader size, hold, and partial-tier toggle; three wallet rows with balance, nonce, and free/busy; the tape with decode tier and skip reason; the miss log; and **per-leader P&L**, because the fastest bot in the world still loses money copying a bad wallet.

## 12. Testing

- **Structural I/O guard.** The fire path receives no client, provider, or runtime handle, so I/O on it is a compile error rather than a test failure. Phase 2.
- **Golden decode fixtures per venue.** A real leader transaction in, exact `Decoded` / `Route` out. Phase 1.
- **Golden encode fixtures per proving adapter.** Same transaction in, exact expected calldata out. Phase 2. Not a Phase 1 deliverable.
- **Recorded feed frames** as fixtures, including a brotli batch and a reconnect replay.
- **Replay harness.** Run recorded blocks offline and report what we would have fired, at which tier, and whether the hops are in the Phase 2 execute set. This validates coverage across the roster's whole observed flow with nothing at risk, and is the measuring instrument for the Phase 1 and Phase 4 gates.
- **Benchmark harness** for the Phase 0 gate.

## 13. Risks

1. **We fire before the leader's transaction executes.** If theirs reverts, we bought into a move that never happened. `minOut` bounds the damage; it does not remove the exposure.
2. **Partial-tier decode can misread a token** and buy the wrong thing. Bounded by the per-leader toggle, the absolute floor, and the tape.
3. **A silent nonce gap removes a wallet from service** with no obvious symptom. Rollback discipline plus reconciler resync.
4. **Three wallets on the same token compound our own price impact.** Bounded by `max_wallets_per_token`.
5. **Two consumers on one relay is untested.** Nitro kills slow clients; verify the relay's write timeout and client handling in Phase 0, before anything depends on it.
6. **No feed means no trading.** By design (§14) — we alert rather than degrade.
7. **Round-trip cost may exceed the edge.** Even avoiding the 100 bps aggregator fee both ways, a copy still pays a hook's dynamic fee twice, slippage on every hop, and the leader's own impact. **Provisionally answered and looking good:** a study of one profitable leader's 1,800 decoded swaps over ten days puts the median return at a 5–10 second hold near +9% with a 66% win rate, measured on realised pool rates so venue fees on both legs are already inside it, against gas that rounds to nothing at 0.0252 ETH for all 1,800 swaps. The margin survives a lot of pessimism. It is not yet decisive, because those are exits the leader *chose* and a fixed timer does not choose, and because N+1 entry slip is still unmeasured. Both need prices at fixed horizons reconstructed from the full per-token trade tape. Horizon reconstruction stayed backlog and did not block Phase 3. Live size-up stays fail-closed at `entry_delta` +2 or worse. The book graded in [spec 07](./07-nitro-direct-frame-assembly.md) is N+1.
8. **A route source can change under us.** GMGN's ABI is a third party's private interface with no compatibility promise. A silent layout change turns Exact decodes into Unknown ones — a coverage collapse, not a wrong trade, provided the decoder validates structure instead of trusting offsets. The miss log is the alarm.
9. **Hook behaviour is unbounded.** A dynamic-fee hook sets its own fee per swap and can tax, throttle, or reject us. `minOut` is the only real defence, and the per-hook gas ceiling is the second.

## 14. Out of scope

- **Any RPC fallback for entries.** Every other desk falls back to polling when the feed dies and thereby fires at +3 blocks or worse while believing it still works. A copy detected by RPC is a losing trade by construction. If the feed is down we stop trading and alert. RPC stays available only for the reconciler and index backfill.
- Mirroring the leader's sell, take-profit, stop-loss, trailing, ladders.
- Proportional or tiered sizing.
- Cross-chain, Arbitrum-side detection, Solana.
- Modifying `sleeper/`, `core/`, `desk/`, `sniper/`, `pump/`, `dafc/`, `pons-grad/`, or `hive-lead`.
- CCA and any other venue whose contracts are still unknown — those enter through the adapter trait in Phase 4 once the operator supplies example transactions.

## 15. Hard rules

- Box HEAD stays `main`. File-copy only. Never `./deploy/deploy.sh`, never compose, never `systemctl start radar.service`.
- Killed crates stay Exited: `desk-hopper`, `pons-grad`, `dormant-pump`, `dafc-hopper`, `instant-sniper`. Snapshot `docker ps -a` before and after any install and fail if that set moves.
- Own `0600` environment file at `/var/lib/mirror/mirror.env`. Do **not** load sleeper's env or the shared `/opt/radar/.env`.
- `Wants` / `After` the relay, never `BindsTo`.
- Never open the public feed URL from this process. Loopback relay only.
- Never log RPC URLs, private keys, Blockscout Pro keys, or Alchemy keys.
- Do not commit, push, or deploy unless the operator asks.

---

## Open input needed from the operator

**Only one input is still genuinely needed: the roster.** Which wallets to copy, and the per-leader size and hold for each. That is a selection judgment informed by off-chain performance data, and it is the one thing that cannot be derived from the chain.

The launchpad list this section originally asked for is no longer a gate. Decoding one leader's ten days — 1,800 swaps, every one of which parsed — produced the venue census by itself: ten `commandType` values, three of which cover 85% of hops. Anything unidentified is resolved by probing the target address on-chain, which is how `0` was identified as a constant-product pool and `4` as a curve behind an EIP-1167 clone. Sells, field direction, both halves of the route-source fee, the approval shape, and the quote-asset picture are all settled the same way.

So the two questions that used to sit here are now self-service, and both are answered by mining the roster's own history once it exists:

- **Which front-ends the leaders use, and in what proportion.** Three route sources are known; two have Phase 1 decoders (GMGN, e492). Their share of roster flow decides whether the packed-calldata parser for `0x55c20f86…6599` is urgent or optional.
- **Which venues leaders reach directly**, with no router in between. Those need bespoke derivation and are the expensive half of Phase 4.

Give us the wallets and the rest follows.

This input gates **Phase 4** and shapes **Phase 1**. It does not block **Phase 0**, which can start immediately.
