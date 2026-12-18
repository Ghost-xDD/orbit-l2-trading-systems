# Rotating-treasury cheap Instant desk (`c715` current)

**Fourth operator class.** Not Instant industrial (`sniper/`, 3.5 ETH). Not `dafc` / `79fc`. Not the 884f Pons daisy-chain.

They launch on the **same Instant factory** at **exactly ~0.1323 ETH** (from Aug 5). That does not make them the 3.5 ETH guys and does not make them `dafc`. Roster overlap with those desks = 0. Buy-in is ~25× smaller than industrial Instant. Do not put these hoppers on `sniper/` sender lists. Do not put them on `dafc/` nativeDist watches. Do not put Instant hubs on this watch set.

**14d check:** helper + leftover + 10–35 ETH batons go back to Jul 30. The **HOLLUP / NOOT / FLOKI** brand does **not** — that starts Aug 8 with `c715`. Jul 30 was Pons **PONSPET**; Aug 5–7 was Instant frog / pepe / DOGS.

Capital sits on a **rotating EOA treasury** (currently `c715`) plus a **rotating daily operator**. Private helper contracts size throwaway “shooter” EOAs. Shooters buy/sell on UniversalRouter. Throwaway Instant hoppers launch, collect fees, recycle leftover ETH back to treasury/operator.

**Full findings:** [`2026-08-13-findings.md`](./2026-08-13-findings.md)  
**Relay dest catch (2026-08-14):** [`2026-08-14-relay-dest-findings.md`](./2026-08-14-relay-dest-findings.md) — Base `b817` → RH hopper via Relay API; RH operator→Depository is a dead sensor.

Solana leftover sink (do not arm): `HEd6xNAt6ja9MdYYZpnfzcfStfx5xMR7yCV4d8H8fyG6` — Relay chain `792703809`. Same piggy bank as HOLLUP hopper leftover; not a hopper inbound rail.  
**Spec (Act II, 13 August 2026):** [`docs/specs/01-rotating-desk-bridge-hopper.md`](../../docs/specs/01-rotating-desk-bridge-hopper.md) — Entry A locked; sibling `desk/` `:8083`.

`c715` is the treasury **as of 2026-08-13**. It will rotate. The desk is the playbook, not the address. Leftover can fund the next hopper (`e220` → `c92f`) instead of returning to treasury.

```bash
# Instant 7d backfill used to intersect hoppers (already on disk)
# research/instant-deployers/out/instant_deployers_7d.json
# research/instant-deployers/out/events_7d.json
```
