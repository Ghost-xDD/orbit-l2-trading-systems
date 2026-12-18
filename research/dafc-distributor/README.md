# Stealth-distributor desk (`dafc` / `79fc`)

**`dafc` distributors. Not the 3.5 ETH Instant guys.** Different class entirely — different capital, different wallets, different watch list. They may launch on Instant at ~0.1 ETH; that does not make them the industrial Instant desk (`sniper/`, `7E35` hubs).

Third operator desk on Robinhood. Not Instant industrial hubs. Not the 884f one-off daisy-chain.

The coordination rail is a **native-ETH stealth distributor** deployed by the same EOA on two chains:

| Chain | Address | Role |
|-------|---------|------|
| Robinhood | `0xdafc3CA22992E08229885f59af0201C3DCFCc8F4` | Live book. `nativeDist` + `collectNative`. |
| Base | `0x79FC35DB9F8Cf4A9D5b89dDF663f77eEe3CDc33a` | Same 3853-byte bytecode. Same creator. Funds RH Instant hoppers via Relay. |

**Desk ID (2026-08-13):** [`docs/2026-08-13-handoff.md`](./docs/2026-08-13-handoff.md)  
**Full findings:** [`2026-08-13-findings.md`](./2026-08-13-findings.md)

**Product is live** (`dafc/` `:8082`). Ops handoff: [`dafc/docs/2026-08-14-handoff.md`](../../dafc/docs/2026-08-14-handoff.md).  
**Instant entry selection** (do not fire on every create): [`research/dafc-instant-select/`](../dafc-instant-select/).

**Do not** mix watch lists with `sniper/` (the 3.5 ETH Instant class) or the 884f ring in `research/oneoff-deployers/`.

```bash
# traces that produced the numbers (still under oneoff-deployers/)
cd research/oneoff-deployers
python3 trace_dafc.py          # full dafc decode + Pons intersect (slow)
python3 trace_dafc_phase2.py   # c915 / abb2 / b948 / operator profiles
```
