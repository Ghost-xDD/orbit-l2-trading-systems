# Rotating-treasury Instant desk — Design

**Date:** 2026-08-13
**Act:** II (1–25 August 2026).
**Status:** Shipped as `desk/`. Amended 2026-08-20: hopper band, smash-candidate chain, `add805` never-arm, live seeds.
**Findings:** [`research/c715-rotating-desk/2026-08-13-findings.md`](../../research/c715-rotating-desk/2026-08-13-findings.md)
**Relay dest (2026-08-14):** [`research/c715-rotating-desk/2026-08-14-relay-dest-findings.md`](../../research/c715-rotating-desk/2026-08-14-relay-dest-findings.md)
**Sibling desks the same week:** Instant sniper (`sniper/`), dormant-pump (`pump/`), `dafc` hopper (`dafc/`).

These actors are a **rotating EOA treasury + daily operator**. They are not the 3.5 ETH Instant industrial desk, not `dafc` / `79fc`, and not the 884f Pons daisy-chain. Sharing Instant `LiquidityLauncher` does **not** make them the same book. Do **not** add this roster to `sniper/` senders, `pump/` leaders, or the `dafc` hot set.

`c715` is the treasury **as of 2026-08-13**. It will rotate. The product follows two live pointers, not a frozen address.

## 1. Goal

One product: pointer-following hopper copy. Watcher **and** executor.

- Keep `current_treasury`, `current_operator`, and `current_helper` in memory. Detect rotates.
- Arm throwaway hoppers from those pointers (native, LiFi `BridgeData.receiver` including Permit2Proxy, Relay dest via API hash/`user` lookup — never from `depositNative` calldata — leftover → next hopper).
- When an armed hopper **launches**, buy:
  - **Instant** — V4 swap as soon as `PoolKey` is known (**Entry A**, locked)
  - **Pons v1** — V3 `caf681`, first L2 block after the launch block (they Pons’d Jul 30)
- **Pons v2** — watch only. Never buy the bonding curve in v1.
- Size default **0.003 ETH**, dashboard-editable. **No** 3.5 ETH size filter and **no** 0.1323 Instant-size filter — membership is the funding rail, not buy-in.
- **Add** once if a shooter *buys* that token (first `0xea5ef189` → that EOA `execute`, not a dump cluster).
- Exit: sniper TP modes, default **hybrid with the 90s time-to-TP1 guard off**, plus **dump-cluster** force-flat.
- Dashboard is the live pointers and the hopper arm list. It has to look like a product, not a sender table with `c715` glued on.

Instant V4 buy is copied from sniper (or `dafc/` if that module is merged). Pons v1 is the same bounded module as `dafc` (`detect/pons.rs` + `exec/pons.rs`).

## 2. Packaging & deploy boundary

Fourth sibling. Copy runtime. No Cargo workspace. No shared crate this cycle.

| Path | Role |
|---|---|
| `desk/` | Independent Rust package + binary `desk-hopper` + Dockerfile |
| `sniper/` | Instant industrial — **untouched** except as a copy source |
| `pump/` | Dormant-pump — **untouched** except as a copy source (V3 `caf681` exec) |
| `dafc/` | Distributor hoppers — **untouched** except as a copy source (Pons v1, dashboard patterns) |
| `core/` | Untouched |

**Hard constraints:**

- `desk` must **not** depend on `radar-core`, `instant-sniper`, `dormant-pump`, or `dafc-hopper`
- Docker copies **only** `desk/` (and its lockfile)
- Feed / wallet / nonce / gas / TP `decide` / Instant V4 exec / V3 router exec / Pons v1 are **copied**, not imported
- Default bind `127.0.0.1:8083` (sniper `:8080`, pump `:8081`, dafc `:8082`)
- Own keys (`HOT_WALLET_KEYS`). Never share a nonce with sniper, pump, or dafc
- Boot **disarmed**. Kill switch blocks all sends. Arm gates new entries and adds only; open positions still exit
- Live only. No paper mode

## 3. Architecture

```text
┌──────────────────────────────────┐     ┌──────────────────────────────────┐
│ Dashboard                        │────▶│ axum API                         │
│ pointers / hopper arm / tape     │◀────│ pointers + hoppers + positions   │
│ arm kill size gas TP wallets     │     │ SQLite + ArcSwap runtime         │
└──────────────────────────────────┘     └───────────────┬──────────────────┘
                                                         │ pointers + arm set
┌──────────────┐  RH sequencer WS       ┌────────────────▼─────────────────┐
│ RH feed      │───────────────────────▶│ Watcher (fire path)              │
│ (primary)    │                        │ rotate / hopper arm / Instant    │
└──────────────┘                        │ Pons v1 buy · shooter add/dump   │
┌──────────────┐  Alchemy/RPC           └────────────────┬─────────────────┘
│ fallback +   │  smash backfill at boot                 │
│ pointer seed │                                         ▼
└──────────────┘                        ┌────────────────────────────────┐
                                        │ Wallet pool  N keys, N=1 ship  │
                                        └───────────────┬────────────────┘
                                                        ▼
                                        Instant → V4 (sniper copy)
                                        Pons v1 → V3 caf681
                                        add → same pool, same position
                                                        ▼
                                        Position manager (hybrid + dump)
```

Detect **never** hits SQLite, Blockscout, Arkham, or `eth_getCode`. Alchemy `alchemy_getAssetTransfers` (value floor ≥0.25 ETH) is **boot / downtime backfill for pointers only**, not Instant detect. Do not paginate Blockscout on these EOAs — `$2` spray drowns it.

Relay HTTP (`GET /requests/v2` or v3) is **after** `handle_feed_tx` returns — same class as persist-on-arm. It is not on the Instant/Pons fire path. Do not await it before a buy.

## 4. Different class (do not mix)

| | 3.5 ETH Instant (`sniper/`) | Dormant-pump (`pump/`) | `dafc` hopper | This product |
|--|-----------------------------|------------------------|---------------|--------------|
| Capital | Reusable hubs | Same industrial desk, second book | `dafc` / `79fc` batch-pay | Rotating EOA treasury + daily operator |
| Trigger | Named Instant senders | ≥3 ETH `caf681` | Hopper launch after `nativeDist` arm | Hopper launch after **pointer** arm |
| Instant | ~3.5 ETH CREATE | Out of scope | Same factory, 0.003 | Same factory, 0.003. Their Instant is 0.1323 — not a filter |
| Pons | Not built | Out of scope | v1 buy, v2 watch | v1 buy, v2 watch |

Roster overlap with the other three desks is 0. `788423` touched public V3 `caf681` — factory overlap with `pump/`, not operator overlap. Do not ingest that hopper into `pump/`.

Never-arm destinations (rail recips that are plumbing, not hoppers or successor pointers): Instant launcher/strategy, Multicall3, UniversalRouter, Permit2, LiFi Diamond, LiFi Permit2Proxy, Relay Depository, Relay solver `f70d`, Pons v1/v2 factories, `caf681`, WETH, `dafc`, `79fc`, known sweep set, current helper. Do not treat `f70d` as treasury or operator. Do not treat a Base Relay throwaway (`b817`-class) as treasury or operator.

## 5. Address book (seeds, not IDs)

Always compare lowercased. Seeds as of **2026-08-13 ~21:00Z**. Persist pointer updates to SQLite; reload at boot.

### Live pointers

| Role | Address | Notes |
|------|---------|-------|
| Treasury | `0xc715f67de7644ef7BA77e9255F1dE86D7DAAB65D` | Dust working capital (~1e-6 ETH). Last smash: 9.55 to `62a8` at 19:54Z (top-up, not a rotate). Leftover no longer required to land here — see hopper daisy-chain. |
| Operator | `0x62A89722B96991a8cE3cF98d877aBbCcc24208E7` | 24.18 ETH. Took 34.44 from `696a` at 17:38Z. **No** helper CREATE and **no** `0xea5ef189` as of 21:00Z. Sweep/`disperseEther` only into the sweep set. |
| Helper | `0xAC166bAf1c8b6370bcfC236778F5796B72cb7968` | Last `0xea5ef189` from `696a` 15:30Z; `rescueEther` 15:52Z. `62a8` may reuse or replace. Empty helper is allowed. |

### Infra (never-arm)

| Name | Address |
|------|---------|
| LiquidityLauncher | `0x0000ffffbe8efe702c8703ae3477ff5de3d319c0` |
| InstantLaunchStrategy | `0x23f8209572b4a1c2ad88a42749e830791fb027f1` |
| Multicall3 | `0xca11bde05977b3631167028862be2a173976ca11` |
| UniversalRouter | `0x8876789976dEcBfCbBbe364623C63652db8C0904` |
| Permit2 | `0x000000000022D473030F116dDee9F6B43aC78BA3` |
| LiFi Diamond | `0xb477751b76cf82d00a686a1232f5fcd772414af3` |
| LiFi Permit2Proxy | `0x8eABB4E117fB70b346592e013855f6d825F50af1` | RH `GET /v1/chains` `permit2Proxy`. Live `696a`→`6ab5` called this, not the Diamond. |
| Relay Depository | `0x4cd00e387622c35bddb9b4c962c136462338bc31` |
| `f70d` Relay solver | `0xf70da97812cb96acdf810712aa562db8dfa3dbef` |
| Pons v1 factory | `0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb` |
| PonsV2LaunchFactory | `0x7ed598bcef8bd9edd8c97a195c6d13f40801ec7e` |
| Uni V3 router | `0xcaf681a66d020601342297493863e78c959e5cb2` |
| WETH | `0x0bd7d308f8e1639fab988df18a8011f41eacad73` |
| Instant TokenLaunched | topic0 `0x3b3d2bafdcae274a232217e1f80ee4305d3af6aa25c8b14b1681bd68d18042a4` — **deployer = `tx.from`**, topic2 = token |
| Helper size | `0xea5ef189` `(address[] targets, uint256[] amounts)` |
| Shooter pull | `0xb253a978` |

Sweep set (never-arm, never a baton): `0x0936e77b7f2E3813AAD0399bBBB48632399cb8A6`, `0x397303944978b8fd23316904c7037d12d0799204`, `0x506077629e6117f6621b038d06cec3ec5f43995b`, `0x905Ef6052b349f5c6eeda6d09a37450d298578aa`, `0xBcB0Bc88280e88ac50108ad00307ecacae9f4A76`.

### Off-chain leftover (do not arm)

Not EVM. Relay leftover dump, not a hopper and not a desk pointer. Same dest as HOLLUP-era hopper leftover (`4021`, `169c`, `788423`). Recap onto RH exists (`de9e` 6.39 ETH Aug 11); **never** Solana → Base → RH as a hopper inbound rail.

| Name | Value |
|------|-------|
| Solana sink | `HEd6xNAt6ja9MdYYZpnfzcfStfx5xMR7yCV4d8H8fyG6` |
| Relay SVM chain id | `792703809` (`outTxs[0].chainId`) |

Env seeds: `DESK_TREASURY`, `DESK_OPERATOR`, optional `DESK_HELPER`. Dashboard can paste-override a pointer (manual rotate). Force-drop a hopper candidate immediately.

Relay lookup (off fire path): `RELAY_API_URL` default `https://api.relay.link`, optional `RELAY_API_KEY` (v3 `x-api-key`; v2 unauthenticated until sunset 2026-11-24), `RELAY_POLL_SECS` default `2`. LiFi Permit2Proxy override: `LIFI_PERMIT2_PROXY`.

## 6. Layer 1 — pointers

In-memory (`ArcSwap`). Persist current treasury / operator / helper. The feed filter is the in-memory set (pointers + **smash candidates** + armed hoppers + current helper + bound shooters).

A smash candidate is watched as a funder **immediately**. Do not wait to classify. The first hopper after `abed`→`68e47` / `696a`→`62a8` is funded by the new EOA minutes later; a watch that only sees the old pointer misses it.

**Candidate successor** when **all** of:

1. Native ETH **≥ 10** from *current* treasury **or** *current* operator. (Operator smash is usually 33–35; treasury smash 12–24. 9.55 was a top-up — do not promote.)
2. Recipient is not never-arm.
3. Recipient is an EOA, **or** a contract just `CREATE`d by that EOA.

Then classify on the next txs (dashboard shows `candidate` until classified):

| Next behavior | Promote to |
|---------------|------------|
| Funds hoppers 0.5–1.2 ETH, **or** hopper leftover starts landing here | **Treasury** — replace leftover sink |
| Calls `0xea5ef189` / funds helper / `disperseEther` into shooters (not only the known sweep set) | **Operator** |
| `CREATE` of an `AC166`-class helper | Operator = creator; helper = new contract. Watch it for `0xea5ef189` |

Second confirm for treasury: leftovers **stop** returning to the old sink. Hopper-to-hopper leftover (below) does **not** by itself dethrone treasury.

**Do not** treat as a baton: `$2` spray, `disperseEther` dust into the sweep set, `f70d` fan-out, 0.4–1 ETH operator drips.

Boot: load pointers from SQLite, else env seeds. Optional Alchemy backfill (≥10 ETH outs from current pointers since last persist) so a downtime smash is not missed. Tag those `detect_source=rpc`.

## 7. Layer 2 — hopper arm

Hoppers are throwaway. Do not persist a museum of `4021` / `a037` / `e220`. Arm is a short-lived set. TTL default **12 hours** from `last_seen`. Tape: 3 min–~5 h typical; `f664` was funded Aug 9 20:50Z and Instant’d **+9.5 h**. 6 h would have dropped that hopper. Dashboard override. Quiet → drop. Paste-and-arm allowed.

**Arm** (upsert, refresh `last_seen`) when the recip is not never-arm:

1. **Native:** 0.5–1.2 ETH from `current_treasury`, `current_operator`, **or a smash candidate** → EOA. Proof: `de9e` 0.778 → `4021`, Instant HOLLUP `4ada` +20 min. A 0.5–1.2 out from a smash candidate also **promotes that candidate to treasury**.
2. **Leftover daisy-chain:** native ≥0.25 ETH from an **already-armed hopper** → EOA. Proof: `e220` 1.194 → `c92f` at 20:00:44Z; `c92f` Instant’d FLOKI UNI +3 min. A treasury/operator-only watch misses this.
3. **LiFi:** current operator (or treasury) `to ==` LiFi Diamond **or** LiFi Permit2Proxy. Unwrap `callDiamondWithPermit2` / `callDiamondWithPermit2Witness` to inner diamond calldata. Decode published `ILiFi.BridgeData.receiver`. Arm that EOA (`lifi`) if not never-arm. Proof: `696a` → Permit2Proxy `0x8eabb4…` 2026-08-12 05:33Z → dest `6ab5`. If undecodable, `stealth-pending`. Do not spray-arm. This seeds the first hopper that later Relays leftover onto a Base throwaway.
4. **Relay — not calldata.** Official `depositNative(address depositor, bytes32 id)` has **no destination**. `depositor` is the credited sender; `id` is opaque. Do **not** invent a dest from calldata. **Never** arm every `f70d` recip.
   - **Operator/treasury → RH Depository:** dead sensor. `user ∈ {c715, 696a, 62a8}` has zero Relay requests. `stealth-pending` only. No HTTP.
   - **Armed hopper → RH Depository:** leftover leaving RH. After `handle_feed_tx` returns, `GET {RELAY_API}/requests/v2?hash=<tx>` (v3 + `x-api-key` when `RELAY_API_KEY` is set). Classify `recipient` + `outTxs[0].chainId`:
     - **4663** EOA, not never-arm, amount in hopper band 0.5–1.2 ETH → arm `relay`.
     - **8453** (or any other EVM ≠ 4663) EOA, not never-arm, amount ≥ leftover 0.25 ETH → TTL-arm as a **Relay shuttle** (`relay` badge, same hot set / 12h TTL). Not a desk pointer. Do not seed `DESK_TREASURY` / `DESK_OPERATOR`. Do not sticky-pointer `b817`.
     - Solana (`outTxs.chainId == 792703809` or non-hex recipient, sink `HEd6xNAt6ja9MdYYZpnfzcfStfx5xMR7yCV4d8H8fyG6`) → leftover dump, do not arm.
     - Lookup fail / empty → leave `stealth-pending`.
   - **Shuttle → next RH hopper:** after arming a shuttle, poll `GET ?user=<shuttle>` off the fire path (default every 2s until that hopper TTL). When dest chain is **4663**, recipient not never-arm, amount 0.5–1.2 ETH → arm that EOA `relay`. Proof: `6ab5` leftover hash `0x35c1379f…` → Base `b817`, then `b817` → `a037` fill `0x087e45a0…` (0.70 ETH, Instant +4 min, NOOT `2b69` 772k). Do not add a Base sequencer feed. v2 sunset **2026-11-24**; ship v3 + key when available. v2 `fillTxHash` / `depositTxHash` / `recipient` filters are broken — use `hash=` or `user=` only.
5. **Paste-and-arm** from the dashboard. Escape if LiFi is missed and the Base shuttle is unknown.

Source badge: `native` | `leftover` | `lifi` | `relay` | `manual`. Badge only; all copy the same way. A Base shuttle and an RH hopper both badge `relay`.

Do **not** `eth_getCode` / nonce-check on the detect → send path. Never-arm is the filter. A false-positive candidate that never Instant/Pons launches never buys. TTL drops it.

Relay-funded first hops (`a037`, `e220`) are caught by **4** (hopper leftover hash → shuttle poll), not by decoding operator calldata. Native leftover daisy-chain (`e220` → `c92f`) still requires that first Relay hopper already armed. Do not widen to “every Instant 0.1323 on the factory.”

## 8. Layer 3 — entry (locked)

**Entry A.** Snipe Instant CREATE (and Pons v1 `launchToken`) from an armed hopper, **or** from current treasury / operator / smash candidate. Identity is the filter. Hopper UR `execute` is **not** a print signal — `e220` self-bought every dead FLOKI hop; `c92f` did the same on hop #4. Waiting for UR is the same bags at a worse fill.

Shooter `0xea5ef189` is **not** the entry. HOODbit never used shooters (556k, hop #1 of a new ticker). On NOOT `2b69` the last `0xea5ef189` was 53s before the same-second dump. `4ada` shooters were the next day.

### 8.1 Launch detect → venue

Buy when `tx.from` is an **armed hopper**, **current treasury**, **current operator**, or **smash candidate** (enabled, hopper not expired). `de9e` Instant’d HOLLUP `eb6015` itself — a hopper-only gate misses operator self-launches.

| Venue | How we know | Buy? | Clock |
|-------|-------------|------|-------|
| Instant | `tx.from` in that set, touches Instant launcher/strategy (often `to` = Multicall3 `aggregate3Value`) | Yes — V4 | Fire as soon as token/`PoolKey` known. No L1 window, no 5% cap. Cannot land inside the atomic launch+buy. |
| Pons v1 | that set = TokenLaunched **topic2** (or `launchToken` `tx.from` on v1 factory) | Yes — V3 `caf681` | Launch block is `LaunchBlockBuyBlocked`. Hyperfast = **first L2 tx after the launch block**. Pre-encode from launch-block logs. |
| Pons v2 | that set = `launchToken` `tx.from` on `7ed598` | **No** | Dashboard: **watched, not bought**. |

Instant TokenLaunched **topic2 is the token**, not the deployer.

Dedup: one live attempt per `(token, hopper)`. Cap concurrent open positions at **3**.

**Hop #1 of a new ticker** is a dashboard badge (`new_ticker`), not a hard skip. Requiring a prior miss would have skipped HOODbit. FLOKI retries still miss — retry is not a savior either. Buy every armed-hopper launch; let size + exit handle 3/10.

### 8.2 Add (shooter buy, once)

While a position on that token is **still open**:

1. Current operator or current helper emits `0xea5ef189` sizing EOA `S`.
2. `S` `execute`s on UniversalRouter against that token.
3. That Unix second is **not** a dump cluster (below).

Then **add** once (`add_eth`, default 0.003). Same position, same exit snapshot. If already flat, do **not** re-enter on a shooter buy (avoids the NOOT dump a day later).

Hopper self-`execute` does **not** add. They do that on duds.

### 8.3 Dump cluster (locked)

**Trigger:** ≥ **3** successful UniversalRouter `execute` calls against the **same token**, from **distinct** `from` addresses, sharing the same Unix second.

Proof: NOOT `2b69` 2026-08-13 15:31:51Z (four sampled shooters).

**Then:**

1. **No new buys and no adds** on that token
2. **Force-flat** the open position on that token
3. Still **arm** leftover dests (they may be the next hopper)

This does not print. It stops buying extract. Dashboard shows a distinct dump event. Threshold default 3, editable.

## 9. Execution

### 9.1 Wallet pool

Env: `HOT_WALLET_KEYS` (comma-separated). Design for N. **Ship N=1.**

Each key: own `NonceManager` + `ExecSendLock`. A signal picks a free wallet. If all are in-flight, queue. Never share a nonce across wallets or with sniper/pump/dafc.

### 9.2 Instant (copy sniper V4)

Same fingerprint and `buy_exact_eth` path as sniper. Size = 0.003 ETH (or override). Submit when `PoolKey` is known. No honeypot, sim, MC gate, or restriction wait. Add uses the same path.

### 9.3 Pons v1 (copy dafc hyperfast)

Buy: payable `exactInputSingle` WETH → token on `caf681`. Do **not** send on the launch L2 block. Pre-encode during that block; broadcast as soon as the next L2 block is the head.

If `dafc/` is not merged at implement time, copy the Pons v1 module from that spec, not from `pump/` (pump is dormant-reopen, different trigger).

### 9.4 Pons v2

No `curve.buy()`.

### 9.5 Size and gas

- Global default **0.003 ETH**, dashboard-editable
- Separate **add** default **0.003 ETH**, once per token
- Per-hopper override allowed
- Same size Instant and Pons v1
- Gas: dashboard gwei knob, same mapping as sniper

## 10. Exit

Copy sniper `decide_exit` and named modes (`scalp` / `hybrid` / `trim` / `runner` / `clip`). Manual flatten always works. Profile snapshotted at entry; add does not reset it.

**Default `hybrid`, with `time_to_tp1` disabled** and `max_hold_secs` **3600**.

Why not sniper/dafc `scalp` (90s to TP1, 120s hold): this desk’s hopper self-buy is often **T+3–34 min** (`4ada` was +34 min). A 90s fuse would flatten HOODbit/`4ada` before their tape. Hopper UR also fires on FLOKI duds, so it cannot be the hold signal. “Fade if it doesn’t follow” here is **hard stop + TP ladder + 1h clock + dump cluster**, not intern-class Instant scalp.

Dump-cluster force-flat is **not** a TP mode. It is an extra full exit on that token.

## 11. Performance

- Sequencer WS is the RH fire path. Supervised reconnect with backoff. Never silently abandon the feed
- RPC fallback tagged `detect_source=rpc` (slower, still fires)
- Dashboard shows feed health
- No SQLite, Blockscout, Arkham, or `eth_getCode` on the detect → send path
- No sim / honeypot / roster / MC / Instant-size gate
- Instant: pre-encode V4 once `PoolKey` is known
- Pons v1: receipt on launch block is allowed; send is the next L2 tx
- Alchemy pointer backfill is a separate boot task

## 12. Errors

| Case | Behavior |
|------|----------|
| Feed drop | Reconnect; RPC fallback stays up; dashboard `FEED DOWN` |
| Buy revert / not included | ≤1 bounded retry, then fail + stats |
| Pons v1 `LaunchBlockBuyBlocked` | Do not retry that block; send next L2 |
| All wallets in-flight | Queue; never share a nonce |
| Dump cluster | Skip buys/adds on that token; force-flat it |
| Pons v2 launch | Event only; never submit |
| Kill | No sends; exits still run |
| Stuck nonce | Per-wallet; same-nonce replace; never double-buy the same token |
| Process restart | Reload pointers + arm set + open positions from SQLite, then accept new entries |
| Undecodable LiFi dest | `stealth-pending`; do not arm `f70d` recips |
| Operator/treasury → Relay Depository | `stealth-pending`; no HTTP |
| Hopper → Relay lookup fail | `stealth-pending`; retry is the next poll / next leftover, not a fire-path block |
| Relay dest is Solana sink | ignore; not a hopper |
| Helper empty / quiet | Still snipe armed-hopper CREATE. Adds simply never fire |

## 13. Dashboard

Product name **desk-hopper**. Operator surface. Visual quality is in scope — layout, type, and state must be designed, not a restyle of the sniper tables.

**Status word** (color): `DISARMED` / `ARMED` / `KILLED` / `FEED DOWN`. Kill is a distinct red control. Size (ETH), add size, gas, hopper TTL, TP sit next to Armed. Wallet-pool row: each key, in-flight or free, nonce. Admin token tucked away.

**Hero: live pointers** (always visible): treasury, operator, helper (or `none`). Each shows last smash / last `0xea5ef189` / last hopper fund. Paste-override + confirm. Candidate successor row when a ≥10 ETH smash is unclassified.

**Hopper arm list** (main stage): short address, source badge, last fund, last launch, venue, `new_ticker` badge, on/off, size override. Quiet countdown vs TTL. Force-drop on the row.

**Paste bar:** `Paste hopper 0x…` with **Watch & arm** / **Watch only**. Invalid address fails in-place.

**Rail tape** (event log): rotate, pointer promote, hopper arm (by source), Instant buy, Pons v1 buy, Pons v2 watched-not-bought, add, dump cluster, stealth-pending, skip, fail. Last ~50.

**Open positions first**, then recent. Flatten on each open row.

**Today strip:** realized, unrealized, WR, buys, adds, fails, dumps, detect→submit latency.

Pons v2 rows must read **watched, not bought**, not as a failed snipe. `new_ticker` is informational, not a skip reason.

## 14. Out of scope (v1)

- Frozen name lists (`c715`, `696a`, hopper names)
- Auto-buy Instant CREATE on the factory (854 other 0.1323 deployers)
- Arming every `f70d` Relay payout
- Sticky Base pointer / `DESK_RELAY_FUNDER` / `b817` as treasury or operator
- Base sequencer feed (Relay `user=` poll is the shuttle sensor)
- Arming the Solana leftover sink
- Relay webhooks / WS (keyed to *our* quotes; their `referrer: relay.link` UI will not hit us)
- Using hopper UR `execute` as the entry gate
- Re-entering a flattened token on a late shooter buy
- Wiring this set into `sniper/` / `pump/` / `dafc/`
- Instant 0.1323 or 3.5 ETH size filters
- Pons v2 `curve.buy()`
- Bytecode-diff of helpers (`dd1ea` / `AC166` / …) — selectors already match
- Walking `4d51` before Jul 28
- Shared wallet with sniper, pump, or dafc
- Paper mode
- Extracting a shared `rh-runtime` crate this cycle

## 15. Success criteria

1. AWS/Docker image builds `desk/` without compiling `core`, `sniper`, `pump`, or `dafc`
2. ≥10 ETH smash from current treasury/operator to a non-never-arm EOA → candidate pointer on the dashboard without restart
3. 0.5–1.2 ETH from a current pointer → fresh EOA → that EOA Instant launch → V4 buy with `detect_source=feed` when feed is healthy
4. Armed hopper leftover ≥0.25 ETH to a new EOA → that EOA Instant launch → V4 buy (the `e220` → `c92f` path)
5. Armed hopper Pons v1 `launchToken` → V3 buy on the **next** L2 block, never the launch block
6. Pons v2 `launchToken` from an armed hopper → dashboard event, **zero** buy txs
7. First `0xea5ef189` + that shooter UR `execute` on an **open** token → one add; dump cluster that same second → no add, position flattened
8. ≥3 distinct UR `execute` on the same token in one Unix second → dump event, that position flattened
9. Kill stops further sends; N=1 wallet pool does not share nonces with sniper/pump/dafc
10. Dashboard can edit size (default 0.003), add size, gas, hopper TTL, TP; pointers and hopper arm list are the hero
11. Boot with empty helper still snipes armed-hopper Instant (`62a8` has not called `AC166`)
12. Operator/treasury → Permit2Proxy with published `BridgeData.receiver` `6ab5` → that EOA armed `lifi`. Armed hopper `depositNative` on RH whose Relay `hash=` dest is Base `b817` → shuttle armed `relay`. That shuttle’s next `user=` intent dest `a037` on 4663 → hopper armed `relay`. Operator → RH Depository does **not** HTTP and does not arm. `f70d` recips are never spray-armed.

## 16. Implementation order (preview)

1. Scaffold `desk/` + Dockerfile (copy feed/wallet/nonce/gas/TP/V4 from sniper)
2. Pointer state + rotate detect + never-arm + SQLite persist + paste-override
3. Hopper arm (native + leftover daisy-chain) + TTL + Instant detect + V4 exec
4. LiFi `BridgeData.receiver` (Permit2Proxy unwrap) + hopper Relay `hash=` / shuttle `user=` lookup; operator→Relay stays stealth-pending
5. Pons v1 detect + hyperfast V3 exec
6. Shooter add + dump cluster + hybrid position manager (no 90s TP1 guard)
7. Dashboard (pointers + arm list + tape)

The shipped binary is `desk/`.
