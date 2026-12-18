# Cluster watch (LLM brief)

Robinhood Chain research tool. **Not** wired to `sniper/` or `radar-core`. Read-only Blockscout. No keys required.

This desk launches on **both** venues: **Pons** (`launchToken` / `launchAndBuy`) and **Instant** (Pools.trade `CREATE` + ~3.5 ETH). Treat them as the same operator rotating identities. Copytrade/sniper execution for Instant already exists elsewhere; Pons copytrade is not wired yet. This folder is intel for **both**.

## What this is

An industrial meme desk rotates **disposable deployer EOAs**. Capital lives on a few hubs. A hub drips ~10–30 ETH into a fresh wallet; that wallet then fires Pons and/or Instant. Identities last **1–7 days**. Watching the four “seed” deployers is stale; watching hub outs is how you see the **next** sender.

`watch_next.py` is the periodic command. `roster.json` is the known desk as of 2026-08-13. Do not re-run the 24d factory census unless the roster is clearly wrong.

## Thesis (do not unlearn)

- Seeds do **not** share spray wallets. Cluster membership is **hub-only**.
- Shared joint: `0x5432c5b33248a2e35b805c2d920d93ed63e68124` (working capital). Touches treasury + both relays.
- `0xcaf681…` Uniswap pool flow is **not** a funder (Arkham). Ignore it.
- Direct seed↔seed native ETH overlap ≥0.05: **none**.
- Same playbook on both venues: Instant buy-in often **~3.5–3.9 ETH**, but Instant `CREATE` may attach **0 ETH** (buy is inside the tx). **Never count launches from the newest Blockscout pages** — spray/fee-harvest drowns them. Use Pons `TokenLaunched` (topic2 = deployer) and Instant `TokenLaunched` (`tx.from`).
- Same wallet often **hops venues** (Pons day → Instant day, or the reverse). A Pons-live identity is still this desk.
- Hub → EOA → sibling in minutes is a **relay hop**, not a new deployer. Do not WATCH it.
- A known sibling that got a top-up but has **0 launches this window** is quiet / fee-farming, not “next identity”. Last launch can be weeks ago.
- 24d Pons chain-wide leaderboard is dominated by unrelated 10k-launch spam bots. Those are **not** this ring. Only hub-funded EOAs.

## Chain / contracts

| Name | Address |
|---|---|
| PonsLaunchFactory | `0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb` |
| LiquidityLauncher (Instant) | `0x0000ffffbe8efe702c8703ae3477ff5de3d319c0` |
| InstantLaunchStrategy | `0x23f8209572b4a1c2ad88a42749e830791fb027f1` |
| Pons TokenLaunched topic0 | `0x1461370115e1c2be79cb529f8cfcbd11316e789d9c6099fc83417b0b4c48c62a` (indexed: token, **deployer**, pool) |
| Instant TokenLaunched topic0 | `0x3b3d2bafdcae274a232217e1f80ee4305d3af6aa25c8b14b1681bd68d18042a4` |
| Blockscout | `https://robinhoodchain.blockscout.com/api/v2` |

## Hubs to follow (full addresses in `roster.json`)

| Role | Address |
|---|---|
| treasury | `0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6` |
| relay (funded 7217) | `0x24f81fed941938f320cdd3aaf5e9301f1665654b` |
| relay (funded 072e) | `0x0eaced04ec017ea0d9985b6bcd16657b5b2dac78` |
| working capital (shared) | `0x5432c5b33248a2e35b805c2d920d93ed63e68124` |
| working capital | `0xfc00aa3b6185e0627543e54de6ec3c5aa57c192e` |
| working capital | `0xb9206df0eea45f14d7851f16637a74b8e5443513` |
| sleeper-spinner | `0x8afa869e6fc12a9b93d672cf0b06c87415cac421` |

Sleeper / dormant-pump identities spin off **`8afa`**, not the industrial treasury. Without `8afa` on this list, new pump-book senders only showed up after a token trended. Watch `8afa` outs ≥3 ETH the same way you watch `7e35` / `5432` outs ≥8 ETH.

Confirmed edges: `24f81` → 10 ETH → treasury (2026-07-19); `24f81` → 24.9 ETH → seed `7217`; `0eaced` → 15.1 ETH → seed `072e`. `24f81` also received Binance ETH on Ethereum (Arkham).

## Seeds (example senders, disposable)

| Address | Notes (as of Aug 12–13 2026) |
|---|---|
| `0x7217f9a7ba3dcdf47ae84e9e6e4d43c58368bbbf` | Instant-native (~23 Instant, 1 Pons) |
| `0x777a1e72cb4bc15cd171eb8a5584599d71ae72ff` | Pons workhorse (487 / 7d) then Instant hop |
| `0x072e4e8a0e3463b00bf93f69a34db4874030819c` | Fresh ~24h Pons identity + Instant probe |
| `0xe1ac2d5200333b9b01602726d3172832aaaaaa8a` | Pons day then Instant day |

Known Instant-capable siblings: `0x9361c7533216ca1d5ebe22a6b89351beb94a0357`, `0xd124f5c41210d6bb15608c8cc5acfaec30885131`, `0x7fd09f95024e764b451a3dec10b76ffa3fb6e783`, `0x04aa91cfffb6eab19f666b3a392993a35c15333e`. Heavy Pons siblings live in `roster.json` (`pons_24d`). Original Pons operator on this treasury: `0x8375a690ecf4f96252bf682b4673181347be31c1`.

## How to run

```bash
cd research/instant-deployers/cluster-watch
python3 watch_next.py                    # last 24h, ≥2 ETH drips + HTML
python3 watch_next.py --hours 12
python3 watch_next.py --min-eth 5
python3 watch_next.py --open             # write HTML and open it
python3 watch_next.py --serve --open     # http://127.0.0.1:8765/index.html
python3 watch_next.py --dashboard-only --open   # rebuild HTML from last snapshot
```

First run: loads `roster.json` as baseline so the 44 known siblings are **not** printed as NEXT. Later runs only print EOAs funded since `out/watch_state.json`.

Stdout / dashboard actions:

1. **ADD TO COPYTRADE** — Pons **or** Instant firing in-window (hub drip **or** known-sender roster peek). Card shows which venue. Do not auto-add to execution.
2. **WATCH** — **new** EOA that still **holds** a hub drip and has 0 factory launches this window. Relays, hub-returns, and known senders with no in-window launches are **not** WATCH.
3. **NEXT / FUNDED NOT LAUNCHED / LAUNCHING NOW** — drip tape. Launching Now is factory-log counts (Pons and Instant).

The watcher peeks seeds plus siblings with Instant history or `pons_24d >= 50`, even if they had no hub drip this window. Otherwise a live sender with no fresh drip is invisible.

JSON: `out/watch_next.json`. HTML: `out/index.html`. State: `out/watch_state.json` (gitignored).

## What NOT to do

- Do not scan 24d of Pons factory logs on a watch pass (`trace_clusters.py` / `pons_launches_24d.json` live one directory up under `out/funding-cluster/` — census only).
- Do not page a deployer’s full spray history (thousands of transfers). Hub outs + a few recipient pages are enough.
- Do not add this to a sniper/copytrade sender list without the user asking. This folder is intel, not execution.
- Do not treat 10k-launch Pons spam EOAs as this cluster.
- Do not reuse a sender’s **Pons** dump clock on their **Instant** fills (777a Instant ≠ 777a Pons). Venue clocks differ; the operator is the same.

## Related (parent folder)

| Path | Role |
|---|---|
| `../trace_clusters.py` | 24d Pons log census + hub graph → `../out/funding-cluster/cluster.json` |
| `../map_funding_clusters.py` | Per-wallet Blockscout (slow; spray-drowned) |
| `../backfill_instant_deployers.py` | Instant TokenLaunched census |
| `sleeper/` | Act II Pons sleeper desk (atomic launch+buy → spray → dump) |
| Cursor canvas `deployer-funding-clusters.canvas.tsx` | Human-facing map of this ring |
