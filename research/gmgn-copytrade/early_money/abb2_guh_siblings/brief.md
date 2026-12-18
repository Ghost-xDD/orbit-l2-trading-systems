# abb2 sibling scan on GUH

Generated: 2026-08-05T11:28:33.265717+00:00

Method: take GUH buyers in first ~120s (traders `start_holding_at`), check Arkham for transfers vs `abb2`.

## Result

Only **2** early GUH wallets link to `abb2`:

| Wallet | GUH entry | Link to abb2 |
|--------|-----------|--------------|
| `0x7a21536f8e89E87a5A2230e188A34448177Ca416` | **+1s** | Funded **$191 ETH** at 19:05 (~29m before) |
| `0x279c73e7757ee2255f1167bbf32468f25a62cc51` | **+25s** | Funded earlier (Jul 13 / Jul 21) — reused sibling, not fresh GUH drip |

**Not** abb2-funded among early set: seeds (2b1f/9a5d/0809/b7be), `9c8f`, and other +1s competitors.

## Other notable +1s competitor (not abb2)

`0x7d43336927cb3e7c211e73854e909421a1b5ee47`
- GUH **+1s**, sniper/top_holder, ~$5.4k profit on holdings pull
- Funded via **Relay** ~$378 ETH at **19:04** (same pre-launch window as 7a21)
- Looks like a parallel one-shot / low-history sniper, different funding rail

## Picture

```
abb2 sandwich factory
  ├─ fresh drip → 7a21 → GUH +1s
  └─ older sibling → 0x279c… → GUH +25s

parallel (Relay) → 0x7d43… → GUH +1s

your seeds → GUH +1s (separate funding graph)
9c8f → GUH +15s (treasury 516ac6…; no abb2 edge)
```

## Takeaway

`abb2` did **not** carpet-fund a pack of GUH same-second wallets in this sample — only `7a21` as a dedicated pre-launch tip, plus one older sibling that also showed up. Competing +1s flow exists on other rails (Relay), still separate from your cabal and from `9c8f`.
